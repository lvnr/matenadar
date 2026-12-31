//! A page's pixels as a PNG file: RGBA, eight bits a channel.
//!
//! Most of a page is type and flat colour, which come out smaller and sooner
//! compressed as they stand; photographs and gradients need their rows filtered
//! first. So a page is cut into strips, each filtered only if that pays and
//! compressed on its own (at the same time, where there are threads), and their
//! streams follow one another in the file.

use std::borrow::Cow;
use std::ops::Range;

use tiny_skia::Pixmap;
use zlib_rs::adler32::{adler32, adler32_combine};
use zlib_rs::crc32::crc32;
use zlib_rs::{Deflate, DeflateFlush, Status, compress_bound};

/// How many bytes of pixels go into a strip, or a row if it has more.
const STRIP: usize = 256 << 10;

/// A pixmap as a PNG file.
pub(crate) fn encode(pixmap: &Pixmap) -> Option<Vec<u8>> {
    Picture { pixmap, half: false }.encode()
}

/// A pixmap at half its size as a PNG file, the same as `encode(&halve(pixmap))`.
pub(crate) fn encode_half(pixmap: &Pixmap) -> Option<Vec<u8>> {
    if pixmap.width() < 2 || pixmap.height() < 2 {
        return encode(&halve(pixmap)?);
    }
    Picture { pixmap, half: true }.encode()
}

/// Halves a pixmap, each pixel the mean of four (premultiplied, so edges blend right).
pub(crate) fn halve(src: &Pixmap) -> Option<Pixmap> {
    let (w, h) = (src.width() / 2, src.height() / 2);
    let mut out = Pixmap::new(w.max(1), h.max(1))?;
    if w > 0 {
        let rows = src.data().chunks_exact(2 * 4 * src.width() as usize);
        for (two, row) in rows.zip(out.data_mut().chunks_exact_mut(4 * w as usize)) {
            halve_row(two, row);
        }
    }
    Some(out)
}

/// One row out of two, which follow each other in `two`.
pub(crate) fn halve_row(two: &[u8], row: &mut [u8]) {
    let (above, below) = two.split_at(two.len() / 2);
    let (above, above_rest) = above.as_chunks::<32>();
    let (below, below_rest) = below.as_chunks::<32>();
    let (row, row_rest) = row.as_chunks_mut::<16>();
    for ((a, b), row) in above.iter().zip(below).zip(row) {
        let mut sums = [0u16; 32];
        for i in 0..32 {
            sums[i] = a[i] as u16 + b[i] as u16;
        }
        for i in 0..16 {
            // The pixel's place among those twice as many.
            let at = i + (i & !3);
            row[i] = ((sums[at] + sums[at + 4] + 2) / 4) as u8;
        }
    }
    for (i, c) in row_rest.iter_mut().enumerate() {
        let at = i + (i & !3);
        let sum = [above_rest[at], above_rest[at + 4], below_rest[at], below_rest[at + 4]].iter().map(|&v| v as u16).sum::<u16>();
        *c = ((sum + 2) / 4) as u8;
    }
}

struct Picture<'a> {
    pixmap: &'a Pixmap,
    /// Whether it is written at half its size.
    half: bool,
}

/// A strip as a finished `IDAT` chunk, with the checksum and the length of what it holds.
struct Packed {
    chunk: Vec<u8>,
    sum: u32,
    len: u64,
}

impl Picture<'_> {
    fn encode(&self) -> Option<Vec<u8>> {
        let shrink = if self.half { 2 } else { 1 };
        let (width, height) = (self.pixmap.width() / shrink, self.pixmap.height() / shrink);
        let stride = 4 * width as usize;
        let (rows, step) = (height as usize, (STRIP / stride).max(1));
        let strips: Vec<Range<usize>> = (0..rows).step_by(step).map(|y| y..(y + step).min(rows)).collect();
        let pack = |strip: Range<usize>| {
            let last = strip.end == rows;
            self.pack(stride, strip, last)
        };
        #[cfg(not(target_arch = "wasm32"))]
        let packed: Option<Vec<Packed>> = {
            use rayon::prelude::*;
            strips.into_par_iter().map(pack).collect()
        };
        #[cfg(target_arch = "wasm32")]
        let packed: Option<Vec<Packed>> = strips.into_iter().map(pack).collect();
        let packed = packed?;

        let mut out = Vec::with_capacity(64 + packed.iter().map(|p| p.chunk.len()).sum::<usize>());
        out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let mut head = [0; 13];
        head[..4].copy_from_slice(&width.to_be_bytes());
        head[4..8].copy_from_slice(&height.to_be_bytes());
        // Eight bits a channel, RGBA; the only compression and filters there are, no interlacing.
        head[8..].copy_from_slice(&[8, 6, 0, 0, 0]);
        write_chunk(&mut out, b"IHDR", &head);
        let mut sum = 1;
        for p in &packed {
            sum = adler32_combine(sum, p.sum, p.len);
            out.extend_from_slice(&p.chunk);
        }
        // The checksum that ends the stream, known once every strip is in.
        write_chunk(&mut out, b"IDAT", &sum.to_be_bytes());
        write_chunk(&mut out, b"IEND", &[]);
        Some(out)
    }

    /// Filters and compresses some rows.
    fn pack(&self, stride: usize, rows: Range<usize>, last: bool) -> Option<Packed> {
        let first = rows.start == 0;
        // With the row above them, which is blank for the first.
        let pixels = self.pixels(stride, rows.start.saturating_sub(1)..rows.end);
        let blank = vec![0; if first { stride } else { 0 }];
        let (above, pixels) = if first { (&blank[..], &pixels[..]) } else { pixels.split_at(stride) };
        let pays = filtering_pays(stride, above, pixels);
        let filtered = filter(stride, above, pixels, pays);

        let mut chunk = Vec::with_capacity(compress_bound(filtered.len()) + 32);
        chunk.extend_from_slice(b"\0\0\0\0IDAT");
        if first {
            // The stream's header: deflate, with a window of 32 KB.
            chunk.extend_from_slice(&[0x78, 0x5e]);
        }
        // Longer matches are worth looking for among filtered rows, where they are rare.
        deflate(&filtered, if pays { 4 } else { 3 }, last, &mut chunk)?;
        let len = u32::try_from(chunk.len() - 8).ok()?;
        chunk[..4].copy_from_slice(&len.to_be_bytes());
        let check = crc32(0, &chunk[4..]);
        chunk.extend_from_slice(&check.to_be_bytes());
        Some(Packed { chunk, sum: adler32(1, &filtered), len: filtered.len() as u64 })
    }

    /// Some rows as straight RGBA (not premultiplied).
    fn pixels(&self, stride: usize, rows: Range<usize>) -> Cow<'_, [u8]> {
        let data = self.pixmap.data();
        let mut pixels = if self.half {
            let two = 2 * 4 * self.pixmap.width() as usize;
            let mut out = vec![0; rows.len() * stride];
            for (two, row) in data[rows.start * two..rows.end * two].chunks_exact(two).zip(out.chunks_exact_mut(stride)) {
                halve_row(two, row);
            }
            Cow::Owned(out)
        } else {
            Cow::Borrowed(&data[rows.start * stride..rows.end * stride])
        };
        if pixels.as_chunks::<4>().0.iter().fold(255, |a, p| a & p[3]) != 255 {
            for p in pixels.to_mut().as_chunks_mut::<4>().0 {
                if p[3] != 255 && *p != [0; 4] {
                    // As tiny-skia does it.
                    let a = p[3] as f64 / 255.0;
                    for c in &mut p[..3] {
                        *c = (*c as f64 / a + 0.5) as u8;
                    }
                }
            }
        }
        pixels
    }
}

/// Whether filtering makes some rows smaller. It does where colours run into one another,
/// as in photographs; type and flat colour have more to gain from repeating what came before.
fn filtering_pays(stride: usize, above: &[u8], pixels: &[u8]) -> bool {
    let (mut plain, mut best, mut same, mut all) = (0u64, 0u64, 0usize, 0usize);
    // A row in four tells.
    let rows = pixels.chunks_exact(stride);
    for (row, above) in rows.clone().zip(std::iter::once(above).chain(rows)).step_by(4) {
        if row != above {
            let costs = costs(row, above);
            plain += costs[0];
            best += costs[1..].iter().min().expect("four filters");
            same += like_the_last(row);
            all += stride / 4;
        }
    }
    100 * best < 35 * plain && 100 * same < 87 * all
}

/// How many pixels are the same as the one before them.
fn like_the_last(row: &[u8]) -> usize {
    let row = row.as_chunks::<4>().0;
    row.iter().zip(&row[1..]).filter(|(a, b)| u32::from_ne_bytes(**a) == u32::from_ne_bytes(**b)).count()
}

/// Rows as they are compressed, each after the number of its filter.
fn filter(stride: usize, above: &[u8], pixels: &[u8], pays: bool) -> Vec<u8> {
    let mut out = vec![0; pixels.len() / stride * (stride + 1)];
    let rows = pixels.chunks_exact(stride);
    for ((row, above), out) in rows.clone().zip(std::iter::once(above).chain(rows)).zip(out.chunks_exact_mut(stride + 1)) {
        let (kind, out) = out.split_first_mut().expect("a byte for the filter");
        if row == above {
            // What is left of it is nothing.
            *kind = UP;
        } else if !pays {
            out.copy_from_slice(row);
        } else {
            let costs = costs(row, above);
            *kind = (SUB..=PAETH).min_by_key(|&k| costs[k as usize]).expect("four filters");
            match *kind {
                SUB => apply(row, above, out, |v, left, _, _| v.wrapping_sub(left)),
                UP => apply(row, above, out, |v, _, up, _| v.wrapping_sub(up)),
                AVERAGE => apply(row, above, out, |v, left, up, _| v.wrapping_sub(mean(left, up))),
                _ => apply(row, above, out, |v, left, up, corner| v.wrapping_sub(paeth(left, up, corner))),
            }
        }
    }
    out
}

// The filters: each byte less the one before it, the one above it, their mean, or the
// one of its three neighbours that a plane through them comes closest to.
const SUB: u8 = 1;
const UP: u8 = 2;
const AVERAGE: u8 = 3;
const PAETH: u8 = 4;

/// Bytes taken at a time, for a compiler to do at once.
const BLOCK: usize = 16;

/// Puts what `f` makes of each byte, the same channel of the pixel before it, above it
/// and before that one into `out`.
#[inline(always)]
fn apply(row: &[u8], above: &[u8], out: &mut [u8], f: impl Fn(u8, u8, u8, u8) -> u8) {
    let n = row.len();
    for i in 0..4 {
        out[i] = f(row[i], 0, above[i], 0);
    }
    let (rows, rest) = out[4..].as_chunks_mut::<BLOCK>();
    let done = 4 + rows.len() * BLOCK;
    let (v, _) = row[4..].as_chunks::<BLOCK>();
    let (left, _) = row[..n - 4].as_chunks::<BLOCK>();
    let (up, _) = above[4..].as_chunks::<BLOCK>();
    let (corner, _) = above[..n - 4].as_chunks::<BLOCK>();
    for ((((out, v), left), up), corner) in rows.iter_mut().zip(v).zip(left).zip(up).zip(corner) {
        for i in 0..BLOCK {
            out[i] = f(v[i], left[i], up[i], corner[i]);
        }
    }
    for (i, out) in rest.iter_mut().enumerate() {
        let i = done + i;
        *out = f(row[i], row[i - 4], above[i], above[i - 4]);
    }
}

/// How far a row is from nothing, as it stands and by each filter: the sum of its bytes,
/// taken as signed.
fn costs(row: &[u8], above: &[u8]) -> [u64; 5] {
    #[inline(always)]
    fn five(v: u8, left: u8, up: u8, corner: u8) -> [u8; 5] {
        let size = |v: u8| (v as i8).unsigned_abs();
        [size(v), size(v.wrapping_sub(left)), size(v.wrapping_sub(up)), size(v.wrapping_sub(mean(left, up))), size(v.wrapping_sub(paeth(left, up, corner)))]
    }
    let n = row.len();
    let mut sums = [0u64; 5];
    let mut add = |costs: [u8; 5]| {
        for (sum, cost) in sums.iter_mut().zip(costs) {
            *sum += cost as u64;
        }
    };
    for i in 0..4 {
        add(five(row[i], 0, above[i], 0));
    }
    let (v, rest) = row[4..].as_chunks::<BLOCK>();
    for i in n - rest.len()..n {
        add(five(row[i], row[i - 4], above[i], above[i - 4]));
    }
    let (left, _) = row[..n - 4].as_chunks::<BLOCK>();
    let (up, _) = above[4..].as_chunks::<BLOCK>();
    let (corner, _) = above[..n - 4].as_chunks::<BLOCK>();
    for (((v, left), up), corner) in v.iter().zip(left).zip(up).zip(corner) {
        let mut costs = [[0u8; BLOCK]; 5];
        for i in 0..BLOCK {
            let five = five(v[i], left[i], up[i], corner[i]);
            for k in 0..5 {
                costs[k][i] = five[k];
            }
        }
        for (sum, costs) in sums.iter_mut().zip(&costs) {
            *sum += costs.iter().map(|&c| c as u16).sum::<u16>() as u64;
        }
    }
    sums
}

#[inline(always)]
fn mean(a: u8, b: u8) -> u8 {
    (a & b) + ((a ^ b) >> 1)
}

/// The PNG specification's predictor, kept within bytes.
#[inline(always)]
fn paeth(left: u8, up: u8, corner: u8) -> u8 {
    // How far left + up - corner is from each of them. Where the corner is not between the
    // other two it is further from it than from either, and how far doesn't matter.
    let (to_left, to_up) = (up.abs_diff(corner), left.abs_diff(corner));
    let to_corner = if (left < corner) == (corner < up) { to_left.abs_diff(to_up) } else { 255 };
    if to_left <= to_up && to_left <= to_corner {
        left
    } else if to_up <= to_corner {
        up
    } else {
        corner
    }
}

/// Compresses `data` to the end of `out`, up to a whole byte, or to the stream's end if it is
/// the `last`.
fn deflate(data: &[u8], level: i32, last: bool, out: &mut Vec<u8>) -> Option<()> {
    let start = out.len();
    out.resize(out.capacity(), 0);
    let flush = if last { DeflateFlush::Finish } else { DeflateFlush::SyncFlush };
    let mut stream = Deflate::new(level, false, 15);
    loop {
        let status = stream.compress(&data[stream.total_in() as usize..], &mut out[start + stream.total_out() as usize..], flush).ok()?;
        let end = start + stream.total_out() as usize;
        // A flush is through once it leaves room.
        if status == Status::StreamEnd || (!last && stream.total_in() as usize == data.len() && end < out.len()) {
            out.truncate(end);
            return Some(());
        }
        out.resize(2 * out.len(), 0);
    }
}

fn write_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let check = crc32(0, &out[start..]);
    out.extend_from_slice(&check.to_be_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pictures of every kind of row there is: blank, repeated, flat, in steps, gradients and
    /// noise, some see-through, at sizes that leave a rest of every length.
    fn pictures() -> Vec<Pixmap> {
        let mut seed = 9u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let mut out = vec![];
        for (w, h) in [(1, 1), (1, 9), (2, 2), (2, 3), (3, 2), (5, 7), (8, 8), (13, 40), (33, 21), (64, 64), (300, 700), (1021, 130), (70_000, 3)] {
            for kind in 0..7 {
                let mut p = Pixmap::new(w, h).unwrap();
                let clear = kind >= 4;
                for (i, px) in p.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let (x, y) = (i as u32 % w, i as u32 / w);
                    let v = match kind {
                        0 => 0xffff_ffff,
                        1 | 4 => (x / 7).wrapping_mul(0x0031_1705) ^ (y / 11).wrapping_mul(0x0005_2307),
                        2 | 5 => (x * 255 / w) | (y * 255 / h) << 8 | ((x + y) * 255 / (w + h)) << 16,
                        _ => next(),
                    };
                    *px = v.to_le_bytes();
                    px[3] = if clear && y % 5 != 0 { (x * 3 + y) as u8 } else { 255 };
                    let a = px[3];
                    px[..3].iter_mut().for_each(|c| *c = (*c).min(a));
                }
                out.push(p);
            }
        }
        out
    }

    fn decode(png: &[u8]) -> (u32, u32, Vec<u8>) {
        let image = image::load_from_memory_with_format(png, image::ImageFormat::Png).unwrap();
        assert_eq!(image.color(), image::ColorType::Rgba8);
        let image = image.into_rgba8();
        (image.width(), image.height(), image.into_raw())
    }

    #[test]
    fn files_hold_the_pixels_tiny_skia_writes() {
        for p in pictures() {
            let ours = decode(&encode(&p).unwrap());
            assert_eq!(ours, decode(&p.encode_png().unwrap()), "{}x{}", p.width(), p.height());
        }
    }

    #[test]
    fn a_page_is_halved_as_it_is_written() {
        for p in pictures() {
            let (w, h) = (p.width() / 2, p.height() / 2);
            let mut half = Pixmap::new(w.max(1), h.max(1)).unwrap();
            for y in 0..h as usize {
                for x in 0..w as usize {
                    for c in 0..4 {
                        let at = |dx: usize, dy: usize| p.data()[((2 * y + dy) * p.width() as usize + 2 * x + dx) * 4 + c] as u32;
                        half.data_mut()[(y * w as usize + x) * 4 + c] = ((at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1) + 2) / 4) as u8;
                    }
                }
            }
            assert!(halve(&p).unwrap() == half, "{}x{}", p.width(), p.height());
            assert_eq!(decode(&encode_half(&p).unwrap()), decode(&half.encode_png().unwrap()), "{}x{}", p.width(), p.height());
        }
    }

    #[test]
    fn the_predictor_is_the_specifications() {
        for left in 0..=255u8 {
            for up in (0..=255u8).step_by(3) {
                for corner in 0..=255u8 {
                    let p = left as i32 + up as i32 - corner as i32;
                    let [a, b, c] = [left, up, corner].map(|v| (p - v as i32).abs());
                    let expected = if a <= b && a <= c { left } else if b <= c { up } else { corner };
                    assert_eq!(paeth(left, up, corner), expected, "{left} {up} {corner}");
                }
            }
        }
    }

    #[test]
    fn repeated_and_flat_pictures_stay_small() {
        let mut p = Pixmap::new(850, 1100).unwrap();
        p.fill(tiny_skia::Color::WHITE);
        assert!(encode(&p).unwrap().len() < 8 * 1024);
    }
}
