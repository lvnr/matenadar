//! A picture as a JPEG file: byte for byte the one the `image` crate's encoder writes
//! (baseline, every channel at full size, the specification's codes), in a fraction of
//! the time.
//!
//! A picture is cut into strips of blocks, each turned into bits on its own (at the same
//! time, where there are threads), and the strips' bits are joined at the end. Blocks of one
//! colour, which most of a page is, need no transform.

use std::ops::Range;

use image::codecs::jpeg::JpegEncoder;
use image::error::EncodingError;
use image::{DynamicImage, ExtendedColorType, ImageEncoder as _, ImageError, ImageFormat, ImageResult};
use tiny_skia::Pixmap;

use crate::png::{halve, halve_row};

/// How many rows of blocks go into a strip.
const STRIP: usize = 16;

/// RGB pixels, a byte for each channel, as a JPEG file of `quality` 1 to 100.
pub fn encode_rgb(width: u32, height: u32, pixels: &[u8], quality: u8) -> ImageResult<Vec<u8>> {
    encode(Pixels::Rgb(pixels), width, height, quality)
}

/// What `image` writes for a picture of any kind, at `quality` 1 to 100.
pub(crate) fn encode_image(img: &DynamicImage, quality: u8) -> ImageResult<Vec<u8>> {
    let (width, height) = (img.width(), img.height());
    match img {
        DynamicImage::ImageRgb8(img) => encode(Pixels::Rgb(img), width, height, quality),
        DynamicImage::ImageLuma8(img) => encode(Pixels::Gray(img), width, height, quality),
        _ if img.color().has_color() => encode(Pixels::Rgb(&img.to_rgb8()), width, height, quality),
        _ => encode(Pixels::Gray(&img.to_luma8()), width, height, quality),
    }
}

/// A drawn page on white paper; `half` its size if it was drawn at twice that.
pub(crate) fn encode_page(page: &Pixmap, half: bool, quality: u8) -> Option<(u32, u32, Vec<u8>)> {
    let (width, height) = (page.width(), page.height());
    let (pixels, width, height) = if !half {
        (Pixels::Page(page), width, height)
    } else if width > 1 && height > 1 {
        (Pixels::Twice(page), width / 2, height / 2)
    } else {
        return encode_page(&halve(page)?, false, quality);
    };
    Some((width, height, encode(pixels, width, height, quality).ok()?))
}

/// Where a file's pixels come from.
enum Pixels<'a> {
    Gray(&'a [u8]),
    Rgb(&'a [u8]),
    /// A page's, premultiplied, put on white paper.
    Page(&'a Pixmap),
    /// A page's drawn at twice its size.
    Twice(&'a Pixmap),
}

fn encode(pixels: Pixels, width: u32, height: u32, quality: u8) -> ImageResult<Vec<u8>> {
    let tables = Tables::new(&pixels, width, height, quality)?;
    let (width, height) = (width as usize, height as usize);
    let rows = height.div_ceil(8);
    let strips: Vec<Range<usize>> = (0..rows).step_by(STRIP).map(|y| y..(y + STRIP).min(rows)).collect();
    let work = |rows: Range<usize>| Strip::new(&pixels, width, height, rows, &tables);
    #[cfg(not(target_arch = "wasm32"))]
    let strips: Vec<Strip> = {
        use rayon::prelude::*;
        strips.into_par_iter().map(work).collect()
    };
    #[cfg(target_arch = "wasm32")]
    let strips: Vec<Strip> = strips.into_iter().map(work).collect();

    let mut bits = Bits::default();
    let mut before = [0; 3];
    for strip in &strips {
        for (channel, block) in strip.first.iter().enumerate() {
            bits.block(block, before[channel], tables.codes(channel));
        }
        bits.append(&strip.bits);
        before = strip.last;
    }
    let mut out = tables.header;
    bits.write(&mut out);
    out.extend_from_slice(&[0xff, END]);
    Ok(out)
}

impl Pixels<'_> {
    /// How many channels a file of them has: brightness, and blue and red against it.
    fn channels(&self) -> usize {
        if matches!(self, Pixels::Gray(_)) { 1 } else { 3 }
    }

    /// Row `y` as those channels, one after the other in `out`, each `stride` bytes long;
    /// `row` is somewhere to work. Tells whether it has any colour.
    fn split(&self, y: usize, width: usize, stride: usize, out: &mut [&mut [u8]], row: &mut Vec<u8>) -> bool {
        fn of<const N: usize>(row: &[u8], out: &mut [&mut [u8]], rgb: impl Fn(&[u8; N]) -> [u8; 3]) -> bool {
            let [light, blue, red] = out else { unreachable!("three channels") };
            let row = row.as_chunks::<N>().0;
            // Most pages of a book have no colour.
            let gray = row.chunks(256).all(|some| {
                let mut unlike = 0;
                for px in some {
                    let [r, g, b] = rgb(px);
                    unlike |= (r ^ g) | (g ^ b);
                }
                unlike == 0
            });
            if gray {
                light.iter_mut().zip(row).for_each(|(light, px)| *light = rgb(px)[0]);
                blue.fill(128);
                red.fill(128);
                return false;
            }
            for (((px, light), blue), red) in row.iter().zip(&mut **light).zip(&mut **blue).zip(&mut **red) {
                let [r, g, b] = rgb(px).map(i32::from);
                // BT.601 in 16 bits' fixed point, rounded.
                *light = ((19595 * r + 38469 * g + 7471 * b + 0x7fff) >> 16) as u8;
                *blue = ((32768 * b - 11059 * r - 21709 * g + 0x80_7fff) >> 16) as u8;
                *red = ((32768 * r - 27439 * g - 5329 * b + 0x80_7fff) >> 16) as u8;
            }
            true
        }
        // Over white, each channel gains what the alpha leaves.
        let on_paper = |&[r, g, b, a]: &[u8; 4]| [r, g, b].map(|c| c.saturating_add(255 - a));
        debug_assert!(width <= stride);
        match self {
            Pixels::Gray(px) => {
                out[0][..width].copy_from_slice(&px[y * width..][..width]);
                false
            }
            Pixels::Rgb(px) => of(&px[3 * y * width..][..3 * width], out, |&[r, g, b]| [r, g, b]),
            Pixels::Page(page) => of(&page.data()[4 * y * width..][..4 * width], out, on_paper),
            Pixels::Twice(page) => {
                let two = 8 * page.width() as usize;
                row.resize(4 * width, 0);
                halve_row(&page.data()[y * two..][..two], row);
                of(row, out, on_paper)
            }
        }
    }
}

/// Some rows of blocks, as bits.
struct Strip {
    /// The first block of each channel, which is written against the strip before's last.
    first: Vec<Block>,
    /// Each channel's last block's first coefficient.
    last: [i16; 3],
    /// All blocks but the first.
    bits: Bits,
}

impl Strip {
    fn new(pixels: &Pixels, width: usize, height: usize, rows: Range<usize>, tables: &Tables) -> Strip {
        let channels = pixels.channels();
        let stride = width.next_multiple_of(8);
        let mut planes = vec![0u8; channels * 8 * stride];
        let mut scratch = Vec::new();
        let mut strip = Strip { first: Vec::with_capacity(channels), last: [0; 3], bits: Bits::default() };
        let mut block = Block { coefficients: [0; 64], turns: 0 };
        for row in rows {
            let mut coloured = false;
            for line in 0..8 {
                // Beyond an edge, the pixels nearest to it.
                if 8 * row + line < height {
                    let mut out: Vec<&mut [u8]> = planes.chunks_exact_mut(8 * stride).map(|p| &mut p[line * stride..][..stride]).collect();
                    coloured |= pixels.split(8 * row + line, width, stride, &mut out, &mut scratch);
                    for out in out {
                        let edge = out[width - 1];
                        out[width..].fill(edge);
                    }
                } else {
                    for plane in planes.chunks_exact_mut(8 * stride) {
                        plane.copy_within((line - 1) * stride..line * stride, line * stride);
                    }
                }
            }
            for x in (0..stride).step_by(8) {
                // Without colour, all but the first blocks of blue and red are nothing new.
                let plain = !coloured && x > 0;
                for (channel, plane) in planes.chunks_exact(8 * stride).enumerate().take(if plain { 1 } else { channels }) {
                    let rows = std::array::from_fn(|y| plane[y * stride + x..][..8].try_into().expect("eight bytes"));
                    block.read(&rows, tables, channel);
                    if strip.first.len() < channels {
                        strip.first.push(block.clone());
                    } else {
                        strip.bits.block(&block, strip.last[channel], tables.codes(channel));
                    }
                    strip.last[channel] = block.coefficients[0];
                }
                if plain && channels > 1 {
                    strip.bits.nothing_new(tables.codes(1));
                }
            }
        }
        strip
    }
}

/// Eight by eight pixels of a channel as what is kept of their frequencies.
#[derive(Clone)]
struct Block {
    /// Row by row; all but the first mean something only if they have a turn.
    coefficients: [i16; 64],
    /// The turns, in the order they are written in, of those that are not zero, but for the first.
    turns: u64,
}

impl Block {
    fn read(&mut self, rows: &[[u8; 8]; 8], tables: &Tables, channel: usize) {
        let scales = &tables.scales[channel.min(1)];
        let flat = u64::from_ne_bytes([rows[0][0]; 8]);
        if rows.iter().fold(0, |unlike, &row| unlike | (u64::from_ne_bytes(row) ^ flat)) == 0 {
            self.coefficients[0] = scaled(8 * (rows[0][0] as i32 - 128), scales[0]);
            self.turns = 0;
            return;
        }
        let frequencies = transform(rows);
        for ((kept, frequency), scale) in self.coefficients.iter_mut().zip(frequencies.as_flattened()).zip(scales) {
            *kept = scaled(frequency / 8, *scale);
        }
        let mut some = [0u8; 64];
        for (some, kept) in some.iter_mut().zip(&self.coefficients) {
            *some = (*kept != 0) as u8;
        }
        self.turns = 0;
        for (row, turns) in some.as_chunks::<8>().0.iter().zip(&tables.turns) {
            // The product gathers the bytes' lowest bits in its highest byte.
            self.turns |= turns[(u64::from_le_bytes(*row).wrapping_mul(0x0102_0408_1020_4080) >> 56) as usize];
        }
        self.turns &= !1;
    }
}

/// `value / by` to the nearest whole number, halves away from zero, given one over `by` (1 to 255).
#[inline(always)]
fn scaled(value: i32, one_over: f32) -> i16 {
    let v = value as f32 * one_over;
    // No quotient but a half itself is as close to a half as this is over it.
    (v + 0.5005f32.copysign(v)) as i16
}

/// The cosine transform of a block, eight times too large, rounded as `image` does it: once
/// across the rows, once down the columns, with the cosines in 13 bits' fixed point.
fn transform(rows: &[[u8; 8]; 8]) -> [[i32; 8]; 8] {
    /// Transforms eight lines at once: `lines[i][n]` is number `i` of line `n`.
    #[inline(always)]
    fn pass<const ACROSS: bool>(lines: &[[i32; 8]; 8]) -> [[i32; 8]; 8] {
        // Across, two bits more than needed are kept for the way down.
        let (up, down, half) = if ACROSS { (2, 11, 1 << 10) } else { (0, 15, 1 << 14) };
        let mut out = [[0; 8]; 8];
        for n in 0..8 {
            let at = |i: usize| lines[i][n];
            let (a, b, c, d) = (at(0) + at(7), at(1) + at(6), at(2) + at(5), at(3) + at(4));
            let (outer, inner) = (a + d, b + c);
            if ACROSS {
                // Samples count from the middle of their range.
                out[0][n] = (outer + inner - 8 * 128) << up;
                out[4][n] = (outer - inner) << up;
            } else {
                out[0][n] = (outer + inner + 2) >> 2;
                out[4][n] = (outer - inner + 2) >> 2;
            }
            let (outer, inner) = (a - d, b - c);
            out[2][n] = (10703 * outer + 4433 * inner + half) >> down;
            out[6][n] = (4433 * outer - 10704 * inner + half) >> down;
            // The cosines of an odd number of sixteenths; some are one off, as sums of rounded
            // parts. (Rounding by less than a half on the way down is what `image` does.)
            let (a, b, c, d) = (at(0) - at(7), at(1) - at(6), at(2) - at(5), at(3) - at(4));
            out[1][n] = (11363 * a + 9633 * b + 6437 * c + 2260 * d + (1 << 10)) >> down;
            out[3][n] = (9633 * a - 2259 * b - 11362 * c - 6436 * d + (1 << 10)) >> down;
            out[5][n] = (6437 * a - 11362 * b + 2261 * c + 9633 * d + (1 << 10)) >> down;
            out[7][n] = (2260 * a - 6436 * b + 9633 * c - 11363 * d + (1 << 10)) >> down;
        }
        out
    }
    let across = pass::<true>(&std::array::from_fn(|x| std::array::from_fn(|y| rows[y][x] as i32)));
    pass::<false>(&std::array::from_fn(|y| std::array::from_fn(|x| across[x][y])))
}

/// The bits that say how long a number is, with zeros where it goes.
#[derive(Clone, Copy, Default)]
struct Code {
    bits: u32,
    /// How many there are with the number.
    len: u32,
}

/// Codes for a block's first coefficient by its length, and for the others by the zeros that
/// go before them and their length.
struct Codes {
    first: [Code; 256],
    others: [Code; 256],
}

/// What a file starts with and the tables in it: for brightness, then for colour.
struct Tables {
    header: Vec<u8>,
    /// What each frequency is multiplied by.
    scales: [[f32; 64]; 2],
    codes: [Codes; 2],
    /// The turns of any of a row's eight coefficients.
    turns: [[u64; 256]; 8],
}

// The markers of the parts a file is made of.
const FRAME: u8 = 0xc0;
const CODES: u8 = 0xc4;
const END: u8 = 0xd9;
const SCAN: u8 = 0xda;
const SCALES: u8 = 0xdb;

impl Tables {
    /// `image`'s own, out of a file it writes for a single pixel.
    fn new(pixels: &Pixels, width: u32, height: u32, quality: u8) -> ImageResult<Tables> {
        let (Ok(w @ 1..), Ok(h @ 1..)) = (u16::try_from(width), u16::try_from(height)) else {
            let why = format!("Invalid image size ({width} x {height}) to encode as JPEG: width and height must be >= 1 and <= 65535");
            return Err(ImageError::Encoding(EncodingError::new(ImageFormat::Jpeg.into(), why)));
        };
        let (color, one) = if pixels.channels() == 1 { (ExtendedColorType::L8, &[0; 1][..]) } else { (ExtendedColorType::Rgb8, &[0; 3][..]) };
        let mut header = Vec::new();
        JpegEncoder::new_with_quality(&mut header, quality).write_image(one, 1, 1, color)?;
        let mut tables = Tables {
            header,
            scales: [[0.0; 64]; 2],
            codes: std::array::from_fn(|_| Codes { first: [Code::default(); 256], others: [Code::default(); 256] }),
            turns: [[0; 256]; 8],
        };
        for (turn, &i) in ORDER.iter().enumerate() {
            for (some, turns) in tables.turns[i as usize / 8].iter_mut().enumerate() {
                *turns |= ((some >> (i % 8) & 1) as u64) << turn;
            }
        }
        let mut at = 2;
        loop {
            let len = u16::from_be_bytes([tables.header[at + 2], tables.header[at + 3]]) as usize;
            let (kind, part) = (tables.header[at + 1], at + 4..at + 2 + len);
            at = part.end;
            match kind {
                FRAME => {
                    tables.header[part.start + 1..][..2].copy_from_slice(&h.to_be_bytes());
                    tables.header[part.start + 3..][..2].copy_from_slice(&w.to_be_bytes());
                }
                SCALES => {
                    let part = &tables.header[part];
                    for (&i, &by) in ORDER.iter().zip(&part[1..]) {
                        tables.scales[part[0] as usize][i as usize] = 1.0 / by as f32;
                    }
                }
                CODES => {
                    let part = &tables.header[part];
                    let codes = &mut tables.codes[(part[0] & 15) as usize];
                    let codes = if part[0] >> 4 == 0 { &mut codes.first } else { &mut codes.others };
                    let (counts, mut values) = part[1..].split_at(16);
                    let mut bits = 0;
                    for (len, &count) in (1..).zip(counts) {
                        let these;
                        (these, values) = values.split_at(count as usize);
                        for &value in these {
                            let number = value as u32 & 15;
                            codes[value as usize] = Code { bits: bits << number, len: len + number };
                            bits += 1;
                        }
                        bits <<= 1;
                    }
                }
                SCAN => {
                    tables.header.truncate(at);
                    return Ok(tables);
                }
                _ => {}
            }
        }
    }

    fn codes(&self, channel: usize) -> &Codes {
        &self.codes[channel.min(1)]
    }
}

/// The order a block's coefficients are written in, by their places in it row by row.
#[rustfmt::skip]
const ORDER: [u8; 64] = [
     0,  1,  8, 16,  9,  2,  3, 10, 17, 24, 32, 25, 18, 11,  4,  5,
    12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13,  6,  7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Bits in a row.
#[derive(Default)]
struct Bits {
    /// Those that fill whole bytes, and room for more.
    bytes: Vec<u8>,
    end: End,
}

/// Where the next bit goes.
#[derive(Clone, Copy, Default)]
struct End {
    /// How many bytes are full.
    at: usize,
    /// The bits after them, fewer than eight, from the highest on.
    word: u64,
    len: u32,
}

impl End {
    /// Adds the lowest `len` of `bits`, with nothing above them.
    #[inline(always)]
    fn put(&mut self, bytes: &mut [u8], bits: u32, len: u32) {
        self.len += len;
        self.word |= (bits as u64) << (64 - self.len);
        bytes[self.at..self.at + 8].copy_from_slice(&self.word.to_be_bytes());
        self.at += (self.len / 8) as usize;
        self.word <<= self.len & !7;
        self.len %= 8;
    }
}

impl Bits {
    /// Makes room for so many more bytes and a word beyond them.
    #[inline(always)]
    fn reserve(&mut self, more: usize) {
        let least = self.end.at + more + 8;
        if self.bytes.len() < least {
            self.bytes.resize(2 * least + (1 << 12), 0);
        }
    }

    fn append(&mut self, other: &Bits) {
        self.reserve(other.end.at + 1);
        let (words, rest) = other.bytes[..other.end.at].as_chunks::<4>();
        for word in words {
            self.end.put(&mut self.bytes, u32::from_be_bytes(*word), 32);
        }
        for &byte in rest {
            self.end.put(&mut self.bytes, byte as u32, 8);
        }
        if other.end.len > 0 {
            self.end.put(&mut self.bytes, (other.end.word >> (64 - other.end.len)) as u32, other.end.len);
        }
    }

    /// Adds a block, its first coefficient as the difference from the one `before`.
    fn block(&mut self, block: &Block, before: i16, codes: &Codes) {
        /// How long a number is, and the bits it is written as: less one if it is negative.
        #[inline(always)]
        fn number(v: i32) -> (u32, u32) {
            let zeros = v.unsigned_abs().leading_zeros();
            (32 - zeros, (v + (v >> 31)) as u32 & (u32::MAX as u64 >> zeros) as u32)
        }
        // No code with its number is longer than 27 bits.
        self.reserve(64 * 27 / 8);
        let (bytes, mut end) = (&mut self.bytes[..], self.end);
        let (len, bits) = number(block.coefficients[0] as i32 - before as i32);
        let code = codes.first[len as usize];
        end.put(bytes, code.bits | bits, code.len);
        let mut turns = block.turns;
        let mut last = 0;
        while turns != 0 {
            let turn = turns.trailing_zeros();
            let mut zeros = turn - last - 1;
            while zeros > 15 {
                end.put(bytes, codes.others[0xf0].bits, codes.others[0xf0].len);
                zeros -= 16;
            }
            let (len, bits) = number(block.coefficients[ORDER[turn as usize] as usize] as i32);
            let code = codes.others[(zeros << 4 | len) as usize];
            end.put(bytes, code.bits | bits, code.len);
            last = turn;
            turns &= turns - 1;
        }
        if last != 63 {
            end.put(bytes, codes.others[0].bits, codes.others[0].len);
        }
        self.end = end;
    }

    /// Adds a block of blue and one of red, both as flat and as strong as those before them.
    fn nothing_new(&mut self, codes: &Codes) {
        self.reserve(16);
        for _ in 0..2 {
            for code in [codes.first[0], codes.others[0]] {
                self.end.put(&mut self.bytes, code.bits, code.len);
            }
        }
    }

    /// Writes the bits as bytes, the last filled up with ones.
    fn write(&self, out: &mut Vec<u8>) {
        /// A byte of ones alone would look like a marker: a zero follows it.
        fn stuffed(bytes: &[u8], out: &mut Vec<u8>) {
            for &byte in bytes {
                out.push(byte);
                if byte == 0xff {
                    out.push(0);
                }
            }
        }
        let End { at, word, len } = self.end;
        out.reserve(at + at / 32 + 16);
        let (words, rest) = self.bytes[..at].as_chunks::<8>();
        for bytes in words {
            // Whether any of the eight is all ones: turned over and less one, it borrows from above.
            let zeros = !u64::from_ne_bytes(*bytes);
            if zeros.wrapping_sub(0x0101_0101_0101_0101) & !zeros & 0x8080_8080_8080_8080 == 0 {
                out.extend_from_slice(bytes);
            } else {
                stuffed(bytes, out);
            }
        }
        stuffed(rest, out);
        if len > 0 {
            stuffed(&[(word >> 56) as u8 | 0xff >> len], out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pictures with every kind of block: white, flat, edges, gradients, noise and the
    /// extremes of each frequency, for sizes that leave a rest of every length.
    fn pictures() -> Vec<(u32, u32, Vec<u8>)> {
        let mut seed = 77u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let mut out = vec![];
        let sizes = [(1, 1), (1, 9), (7, 8), (8, 8), (9, 7), (17, 3), (40, 41), (64, 130), (130, 64), (250, 259), (333, 401), (2, 300), (300, 2)];
        for (w, h) in sizes {
            for kind in 0..8 {
                let wave = [next() % 8, next() % 8, next() % 8, next() % 8];
                let mut px = Vec::new();
                for y in 0..h {
                    for x in 0..w {
                        let rgb = match kind {
                            0 => [255; 3],
                            1 => [(x / 23 * 60) as u8, (y / 19 * 50) as u8, 128],
                            2 => [if (x * 3 + y) % 37 < 9 { 0 } else { 255 }; 3],
                            3 => [(x * 255 / w) as u8, (y * 255 / h) as u8, ((x + y) * 255 / (w + h)) as u8],
                            4 => std::array::from_fn(|_| next() as u8),
                            5 => std::array::from_fn(|_| if next() % 2 == 0 { 0 } else { 255 }),
                            // The sign of one frequency's wave, as strong as can be.
                            6 => {
                                let cos = |n: u32, k: u32| ((2 * (n % 8) + 1) as f64 * k as f64 * std::f64::consts::PI / 16.0).cos();
                                let v = cos(x, wave[0]) * cos(y, wave[1]);
                                let c = cos(x, wave[2]) * cos(y, wave[3]);
                                [if v < 0.0 { 0 } else { 255 }, if v < 0.0 { 0 } else { 255 }, if c < 0.0 { 0 } else { 255 }]
                            }
                            // Flat but for a pixel here and there.
                            _ => if next() % 50 == 0 { [next() as u8; 3] } else { [200, 210, 220] },
                        };
                        px.extend_from_slice(&rgb);
                    }
                }
                out.push((w, h, px));
            }
        }
        out
    }

    /// What `image` itself writes.
    fn reference(img: &DynamicImage, quality: u8) -> Vec<u8> {
        let mut out = Vec::new();
        img.write_with_encoder(JpegEncoder::new_with_quality(&mut out, quality)).unwrap();
        out
    }

    #[test]
    fn files_are_those_image_writes() {
        for (i, (w, h, px)) in pictures().into_iter().enumerate() {
            let img = DynamicImage::ImageRgb8(image::RgbImage::from_raw(w, h, px.clone()).unwrap());
            for quality in [1, 10, 50, 75, 85, 90, 92, 95, 100, (i * 7 % 100 + 1) as u8] {
                assert!(encode_rgb(w, h, &px, quality).unwrap() == reference(&img, quality), "{i}: {w}x{h} at {quality}");
            }
        }
    }

    #[test]
    fn other_kinds_of_pictures_are_turned_as_image_turns_them() {
        for (w, h, px) in pictures().into_iter().skip(8 * 6).step_by(3) {
            let rgb = DynamicImage::ImageRgb8(image::RgbImage::from_raw(w, h, px).unwrap());
            for img in [
                rgb.to_luma8().into(),
                rgb.to_luma16().into(),
                rgb.to_luma_alpha8().into(),
                rgb.to_rgba8().into(),
                rgb.to_rgb16().into(),
                DynamicImage::ImageRgb32F(rgb.to_rgb32f()),
                rgb,
            ] {
                assert!(encode_image(&img, 90).unwrap() == reference(&img, 90), "{w}x{h} {:?}", img.color());
            }
        }
    }

    #[test]
    fn a_page_is_put_on_white_paper() {
        for (w, h) in [(1, 1), (1, 5), (5, 1), (2, 2), (31, 64), (400, 301)] {
            let mut page = Pixmap::new(w, h).unwrap();
            for (i, px) in page.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let a = [255, 0, 90][i / 11 % 3];
                *px = [(i as u8).min(a), (i / 3) as u8 % 90 % a.max(1), a / 2, a];
            }
            for half in [false, true] {
                let pixels = if half { halve(&page).unwrap() } else { page.clone() };
                let rgb: Vec<u8> = pixels.data().as_chunks::<4>().0.iter().flat_map(|p| [0, 1, 2].map(|c| p[c].saturating_add(255 - p[3]))).collect();
                let expected = image::RgbImage::from_raw(pixels.width(), pixels.height(), rgb).unwrap();
                let (width, height, file) = encode_page(&page, half, 85).unwrap();
                assert_eq!((width, height), expected.dimensions());
                assert!(file == reference(&expected.into(), 85), "{w}x{h} half: {half}");
            }
        }
    }

    #[test]
    fn scaling_rounds_as_division_does() {
        for by in 1..=255 {
            for v in -2048..=2048 {
                assert_eq!(scaled(v, 1.0 / by as f32), (v as f32 / by as f32).round() as i16, "{v} / {by}");
            }
        }
    }

    #[test]
    fn a_size_no_file_can_have_is_refused_as_image_refuses_it() {
        for (w, h) in [(0, 5), (5, 0), (65_536, 1)] {
            let px = vec![0; (w * h * 3) as usize];
            let theirs = JpegEncoder::new_with_quality(&mut Vec::new(), 90).write_image(&px, w, h, ExtendedColorType::Rgb8);
            assert_eq!(encode_rgb(w, h, &px, 90).unwrap_err().to_string(), theirs.unwrap_err().to_string());
        }
        let px = vec![7; 65_535 * 3];
        assert!(encode_rgb(65_535, 1, &px, 90).is_ok());
    }
}
