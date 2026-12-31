//! Pictures in a page's SVG. The SVG has a picture's file in it as it is, so nothing needs to
//! be decoded for it: Typst writes the page with the placeholders the layout has, and here
//! the file goes in where a placeholder's stood.

use std::collections::HashMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use typst::foundations::Bytes;
use typst::layout::{Frame, FrameItem};
use typst::visualize::{ExchangeFormat, ImageKind};

/// A picture's file and what it is.
pub(crate) type File = (Bytes, ExchangeFormat);

/// How the address of an SVG picture starts in an SVG, as a placeholder's does.
const DRAWING: &str = "data:image/svg+xml;base64,";

/// Puts pictures into the SVG of a page with `frame`: where one of its images is an SVG whose
/// data `picture` knows by hash, the file it gives.
pub(crate) fn fill(svg: String, frame: &Frame, picture: &mut dyn FnMut(u128) -> Option<File>) -> String {
    let mut files = HashMap::new();
    collect(frame, picture, &mut files);
    let Some(longest) = files.keys().map(String::len).max() else { return svg };
    let mut put = Vec::new();
    for (start, _) in svg.match_indices(DRAWING) {
        let data = start + DRAWING.len();
        let end = data + svg[data..].bytes().take(longest + 1).position(|b| b == b'"').unwrap_or(0);
        if let Some((file, format)) = files.get(&svg[data..end]) {
            put.push((start..end, file, address(*format)));
        }
    }
    let grown: usize = put.iter().map(|(_, file, address)| address.len() + file.len().div_ceil(3) * 4).sum();
    let mut out = String::with_capacity(svg.len() + grown);
    let mut done = 0;
    for (at, file, address) in put {
        out.push_str(&svg[done..at.start]);
        out.push_str(address);
        BASE64.encode_string(file, &mut out);
        done = at.end;
    }
    out.push_str(&svg[done..]);
    out
}

/// Adds the files `picture` gives for the images in `frame`, under the images' own data as an
/// SVG has it.
fn collect(frame: &Frame, picture: &mut dyn FnMut(u128) -> Option<File>, files: &mut HashMap<String, File>) {
    for (_, item) in frame.items() {
        match item {
            FrameItem::Group(group) => collect(&group.frame, picture, files),
            FrameItem::Image(image, ..) => {
                if let ImageKind::Svg(placeholder) = image.kind()
                    && let Some(file) = picture(typst::utils::hash128(placeholder.data().as_slice()))
                {
                    files.insert(BASE64.encode(placeholder.data()), file);
                }
            }
            _ => {}
        }
    }
}

fn address(format: ExchangeFormat) -> &'static str {
    match format {
        ExchangeFormat::Png => "data:image/png;base64,",
        ExchangeFormat::Jpg => "data:image/jpeg;base64,",
        ExchangeFormat::Gif => "data:image/gif;base64,",
        ExchangeFormat::Webp => "data:image/webp;base64,",
    }
}

/// Whether a file is sure to hold a picture Typst can decode: of a common kind, whole and in
/// order. Where it isn't, only decoding tells.
pub(crate) fn is_sound((data, format): &File) -> bool {
    match format {
        ExchangeFormat::Png => png_is_sound(data).is_some(),
        ExchangeFormat::Jpg => jpeg_is_sound(data).is_some(),
        ExchangeFormat::Gif | ExchangeFormat::Webp => false,
    }
}

/// How many pixels Typst is sure to have the memory for: it takes up to 512 MB, and a pixel
/// up to 8 bytes.
const PIXELS: u64 = (512 << 20) / 8;

/// A PNG whose chunks are in order, each as its checksum says.
fn png_is_sound(data: &[u8]) -> Option<()> {
    let mut rest = data.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    let (mut color, mut palette, mut pixels) = (None, false, false);
    let mut last = [0; 4];
    loop {
        let (length, more) = rest.split_first_chunk::<4>()?;
        let (chunk, more) = more.split_at_checked(4usize.checked_add(u32::from_be_bytes(*length) as usize)?)?;
        let (sum, more) = more.split_first_chunk::<4>()?;
        if zlib_rs::crc32::crc32(0, chunk) != u32::from_be_bytes(*sum) {
            return None;
        }
        let (kind, content) = chunk.split_first_chunk::<4>()?;
        match kind {
            b"IHDR" if color.is_none() => {
                let &[w0, w1, w2, w3, h0, h1, h2, h3, depth, kind, 0, 0, 0 | 1] = content else { return None };
                let size = [[w0, w1, w2, w3], [h0, h1, h2, h3]].map(|side| u32::from_be_bytes(side) as u64);
                let common = matches!((kind, depth), (0, 1 | 2 | 4 | 8 | 16) | (3, 1 | 2 | 4 | 8) | (2 | 4 | 6, 8 | 16));
                if !common || !(1..=PIXELS).contains(&(size[0] * size[1])) {
                    return None;
                }
                color = Some(kind);
            }
            b"PLTE" if !palette && !pixels && matches!(content.len(), 3..=768) && content.len() % 3 == 0 => palette = true,
            b"tRNS" if !pixels && matches!((color?, content.len()), (0, 2) | (2, 6) | (3, 1..=256)) => {}
            // The deflated pixels, in one row of chunks.
            b"IDAT" if !pixels => {
                let &[method, flags] = content.first_chunk::<2>()?;
                if method & 0x8f != 8 || flags & 0x20 != 0 || u16::from_be_bytes([method, flags]) % 31 != 0 {
                    return None;
                }
                pixels = true;
            }
            b"IDAT" if last == *b"IDAT" => {}
            b"IEND" => return (pixels && content.is_empty() && (color? != 3 || palette)).then_some(()),
            // What a decoder may leave aside; an animation is another matter.
            _ if kind[0].is_ascii_lowercase() && !matches!(kind, b"tRNS" | b"acTL" | b"fcTL" | b"fdAT") => {}
            _ => return None,
        }
        color?;
        (last, rest) = (*kind, more);
    }
}

/// A JPEG of one scan with all there is to it. What the scan says isn't looked at: the decoder
/// makes a picture of whatever it says, as long as everything around it is in order.
fn jpeg_is_sound(data: &[u8]) -> Option<()> {
    let mut rest = data.strip_prefix(&[0xff, 0xd8])?;
    // The tables given: a bit for each.
    let (mut quantizers, mut codes) = (0u8, [0u8; 2]);
    let mut parts: Option<&[[u8; 3]]> = None;
    loop {
        let (&[0xff, marker], more) = rest.split_first_chunk::<2>()? else { return None };
        let (segment, more) = more.split_at_checked(u16::from_be_bytes(*more.first_chunk()?) as usize)?;
        let mut content = segment.get(2..)?;
        match marker {
            0xc0 | 0xc1 if parts.is_none() => {
                let (&[8, h0, h1, w0, w1, count], factors) = content.split_first_chunk()? else { return None };
                let (factors, []) = factors.as_chunks::<3>() else { return None };
                let size = u16::from_be_bytes([w0, w1]) as u64 * u16::from_be_bytes([h0, h1]) as u64;
                let (&[_, first, _], others) = factors.split_first()?;
                let common = matches!((count, factors.len()), (1, 1) | (3, 3))
                    && matches!(first, 0x11 | 0x12 | 0x21 | 0x22)
                    && others.iter().all(|part| part[1] == 0x11);
                if !common || !(1..=PIXELS).contains(&size) {
                    return None;
                }
                parts = Some(factors);
            }
            0xdb => {
                while let Some((&head, more)) = content.split_first() {
                    if head & 0xf > 3 || head >> 4 > 1 {
                        return None;
                    }
                    quantizers |= 1 << (head & 0xf);
                    content = more.get(64 << (head >> 4)..)?;
                }
            }
            0xc4 => {
                while let Some((&head, more)) = content.split_first() {
                    let (lengths, more) = more.split_first_chunk::<16>()?;
                    let (symbols, more) = more.split_at_checked(lengths.iter().map(|&n| n as usize).sum())?;
                    // Each length must have a code to spare, of ones alone.
                    let used = lengths.iter().try_fold((0u32, 1u32), |(code, all), &n| {
                        let (code, all) = (2 * code + n as u32, 2 * all);
                        (code < all).then_some((code, all))
                    });
                    let known = head >> 4 == 1 || symbols.iter().all(|&symbol| symbol < 16);
                    if head & 0xf > 3 || head >> 4 > 1 || used.is_none() || !known || symbols.len() > 256 {
                        return None;
                    }
                    codes[(head >> 4) as usize] |= 1 << (head & 0xf);
                    content = more;
                }
            }
            0xdd if content.len() == 2 => {}
            // The scan, and nothing after it but the end.
            0xda => {
                let (parts, (count, content)) = (parts?, content.split_first()?);
                let (named, &[0, 63, 0]) = content.split_last_chunk()? else { return None };
                let (named, []) = named.as_chunks::<2>() else { return None };
                let has = |tables: u8, n: u8| n < 4 && tables >> n & 1 == 1;
                let given = |(i, (part, name)): (usize, (&[u8; 3], &[u8; 2]))| {
                    part[0] == name[0]
                        && parts[..i].iter().all(|other| other[0] != part[0])
                        && has(quantizers, part[2])
                        && has(codes[0], name[1] >> 4)
                        && has(codes[1], name[1] & 0xf)
                };
                if (*count as usize, named.len()) != (parts.len(), parts.len()) || !parts.iter().zip(named).enumerate().all(given) {
                    return None;
                }
                // A marker in between is one to start anew at.
                let next = |(&a, &b): (&u8, &u8)| a == 0xff && b != 0 && b & 0xf8 != 0xd0;
                let end = more.iter().zip(more.get(1..)?).position(next)?;
                return (more[end + 1] == 0xd9).then_some(());
            }
            // Of what programs put in for themselves the decoder reads these two.
            0xe1 if content.starts_with(b"http://ns.adobe.com/xmp/extension/\0") && content.len() < 75 => return None,
            0xee if content.starts_with(b"Adobe") && !matches!(content.get(11), Some(0..=2)) => return None,
            0xe0..=0xef | 0xfe if parts.is_none() => {}
            _ => return None,
        }
        rest = more;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, ImageFormat};
    use typst::foundations::Smart;
    use typst::visualize::RasterImage;

    fn files() -> Vec<File> {
        let photo = image::RgbImage::from_fn(21, 13, |x, y| image::Rgb([(x * 11) as u8, (y * 17) as u8, (x * y) as u8]));
        let photo = DynamicImage::from(photo);
        let mut files = Vec::new();
        for picture in [photo.clone(), photo.to_luma8().into(), photo.to_rgba8().into(), photo.to_rgb16().into()] {
            for (kind, format) in [(ImageFormat::Png, ExchangeFormat::Png), (ImageFormat::Jpeg, ExchangeFormat::Jpg)] {
                let mut out = std::io::Cursor::new(Vec::new());
                if picture.write_to(&mut out, kind).is_ok() {
                    files.push((Bytes::new(out.into_inner()), format));
                }
            }
        }
        files
    }

    #[test]
    fn a_sound_file_can_be_decoded_whatever_was_done_to_it() {
        let files = files();
        assert!(files.len() >= 6, "PNGs and JPEGs, in color and without");
        for (data, format) in files {
            assert!(is_sound(&(data.clone(), format)), "{format:?} as it was made");
            let mut damaged = 0;
            for at in 0..data.len() {
                for change in [0x01, 0x80, 0xff] {
                    let mut changed = data.to_vec();
                    changed[at] ^= change;
                    let file = (Bytes::new(changed), format);
                    if is_sound(&file) {
                        assert!(RasterImage::new(file.0, format, Smart::Auto).is_ok(), "{format:?}, byte {at} ^ {change:#x}");
                    } else {
                        damaged += 1;
                    }
                }
                assert!(!is_sound(&(Bytes::new(data[..at].to_vec()), format)), "{format:?}, cut at {at}");
            }
            assert!(damaged > 100, "{format:?}: {damaged} were found damaged");
        }
    }
}
