//! Tones of raster pictures: the grey filter for black-ink interiors, and
//! how much colour a picture holds (for the black-ink check).

use image::{DynamicImage, GenericImageView};
use matenadar_model::element::Filter;

/// The filter's tone curve as a lookup table: input levels, then gamma,
/// then a sigmoid about the middle grey that keeps black black and white
/// white (as ImageMagick's `-sigmoidal-contrast` does).
pub fn curve(f: &Filter) -> [u8; 256] {
    let (b, w) = (f.black.unwrap_or(0.0), f.white.unwrap_or(1.0));
    let gamma = f.gamma.unwrap_or(1.0);
    let c = f.contrast.unwrap_or(0.0);
    let sig = |x: f64| 1.0 / (1.0 + (-c * (x - 0.5)).exp());
    let (s0, s1) = (sig(0.0), sig(1.0));
    let mut lut = [0u8; 256];
    for (i, v) in lut.iter_mut().enumerate() {
        let mut t = ((i as f64 / 255.0 - b) / (w - b).max(1e-6)).clamp(0.0, 1.0);
        if gamma != 1.0 {
            t = t.powf(1.0 / gamma);
        }
        if c > 1e-6 {
            t = (sig(t) - s0) / (s1 - s0);
        }
        *v = (t * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    lut
}

/// Rec. 709 luma of gamma-encoded RGB.
fn luma(r: u8, g: u8, b: u8) -> u8 {
    (0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64).round().clamp(0.0, 255.0) as u8
}

/// The `luma` of each pixel, one after another.
fn lumas<const N: usize>(pixels: &[u8], out: &mut [u8]) {
    const SOME: usize = 32;
    let pixels = pixels.as_chunks::<N>().0;
    for (pixels, out) in pixels.chunks(SOME).zip(out.chunks_mut(SOME)) {
        let mut halves = false;
        for (px, out) in pixels.iter().zip(out.iter_mut()) {
            // In parts of 5000, and a half, for the whole ones to be the rounded value.
            let parts = 1063 * px[0] as u32 + 3576 * px[1] as u32 + 361 * px[2] as u32 + 2500;
            let whole = ((parts as f32 + 0.5) * (1.0 / 5000.0)) as u32;
            // What is just between two values, `luma` rounds either way.
            halves |= whole * 5000 == parts;
            *out = whole as u8;
        }
        if halves {
            for (px, out) in pixels.iter().zip(out) {
                *out = luma(px[0], px[1], px[2]);
            }
        }
    }
}

/// `value`, from 0 to 255, rounded, halves up.
fn rounded(value: f64) -> u8 {
    let whole = value as u8;
    whole + (value - whole as f64 >= 0.5) as u8
}

/// Applies an optional filter and optional opacity scaling (`< 1.0`) to a
/// decoded image in a single pass.
pub fn apply_image(img: &DynamicImage, f: Option<&Filter>, opacity: f64) -> DynamicImage {
    let fade = opacity < 1.0;
    let has_filter = f.is_some_and(|flt| !flt.is_identity());
    if !has_filter && !fade {
        return img.clone();
    }
    let tones = f.map_or_else(|| std::array::from_fn(|i| i as u8), curve);
    let fades: [u8; 256] = std::array::from_fn(|a| if fade { rounded(a as f64 * opacity.max(0.0)) } else { a as u8 });
    let gray = f.is_some_and(|flt| flt.gray);
    let alpha = img.color().has_alpha() || fade;
    match (gray, alpha) {
        (true, false) => {
            let own;
            let rgb = match img.as_rgb8() {
                Some(rgb) => rgb,
                None => {
                    own = img.to_rgb8();
                    &own
                }
            };
            let mut out = image::GrayImage::new(rgb.width(), rgb.height());
            lumas::<3>(rgb.as_raw(), &mut out);
            for v in out.iter_mut() {
                *v = tones[*v as usize];
            }
            DynamicImage::ImageLuma8(out)
        }
        (true, true) => {
            let rgba = img.to_rgba8();
            let mut lines = vec![0; rgba.width() as usize * rgba.height() as usize];
            lumas::<4>(rgba.as_raw(), &mut lines);
            let mut out = image::GrayAlphaImage::new(rgba.width(), rgba.height());
            let pixels = rgba.as_chunks::<4>().0.iter().zip(&lines);
            for (out, (px, luma)) in out.as_chunks_mut::<2>().0.iter_mut().zip(pixels) {
                *out = [tones[*luma as usize], fades[px[3] as usize]];
            }
            DynamicImage::ImageLumaA8(out)
        }
        (false, false) => {
            let mut rgb = img.to_rgb8();
            for v in rgb.iter_mut() {
                *v = tones[*v as usize];
            }
            DynamicImage::ImageRgb8(rgb)
        }
        (false, true) => {
            let mut rgba = img.to_rgba8();
            if has_filter {
                for [r, g, b, _] in rgba.as_chunks_mut::<4>().0 {
                    [*r, *g, *b] = [tones[*r as usize], tones[*g as usize], tones[*b as usize]];
                }
            }
            if fade {
                for [_, _, _, a] in rgba.as_chunks_mut::<4>().0 {
                    *a = fades[*a as usize];
                }
            }
            DynamicImage::ImageRgba8(rgba)
        }
    }
}

/// A resolved linear or radial gradient used as a soft alpha mask on a raster image.
#[derive(Clone, Debug, PartialEq)]
pub enum ResolvedMaskGradient {
    Linear { angle_deg: f64, stops: Vec<([u8; 4], f64)> },
    Radial { center: (f64, f64), radius: f64, stops: Vec<([u8; 4], f64)> },
}

/// A resolved soft/alpha image mask applied lazily at render or PDF export time.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResolvedImageMask {
    /// Feather distance as fraction of image width / height (0.0 = none).
    pub feather_x: f64,
    pub feather_y: f64,
    pub shape_ellipse: bool,
    pub gradient: Option<ResolvedMaskGradient>,
    pub mask_src: Option<String>,
    pub mask_version: u128,
    /// `false` = luminance (white opaque, black transparent); `true` = alpha channel.
    pub mask_alpha_mode: bool,
    pub invert: bool,
}

impl ResolvedImageMask {
    pub fn is_empty(&self) -> bool {
        self.feather_x <= 0.0
            && self.feather_y <= 0.0
            && self.gradient.is_none()
            && self.mask_src.is_none()
    }
}

enum PreparedGradient {
    Linear { dx: f64, dy: f64, inv_span: f64, stops: Vec<(f64, f64)> },
    Radial { cx: f64, cy: f64, inv_radius: f64, stops: Vec<(f64, f64)> },
}

impl PreparedGradient {
    fn from_resolved(g: &ResolvedMaskGradient) -> Self {
        let prep_stops = |stops: &[([u8; 4], f64)]| -> Vec<(f64, f64)> {
            let use_alpha = stops.iter().any(|(c, _)| c[3] < 255);
            let mut out: Vec<(f64, f64)> = stops
                .iter()
                .map(|(c, pos)| {
                    let val = if use_alpha {
                        c[3] as f64 / 255.0
                    } else {
                        (0.2126 * c[0] as f64 + 0.7152 * c[1] as f64 + 0.0722 * c[2] as f64)
                            / 255.0
                    };
                    (*pos, val.clamp(0.0, 1.0))
                })
                .collect();
            out.sort_by(|a, b| a.0.total_cmp(&b.0));
            out
        };
        match g {
            ResolvedMaskGradient::Linear { angle_deg, stops } => {
                let rad = angle_deg.to_radians();
                let (dy, dx) = rad.sin_cos();
                let span = (dx.abs() + dy.abs()).max(1e-9);
                PreparedGradient::Linear {
                    dx,
                    dy,
                    inv_span: 1.0 / span,
                    stops: prep_stops(stops),
                }
            }
            ResolvedMaskGradient::Radial { center, radius, stops } => PreparedGradient::Radial {
                cx: center.0,
                cy: center.1,
                inv_radius: 1.0 / radius.max(1e-6),
                stops: prep_stops(stops),
            },
        }
    }

    #[inline]
    fn eval(&self, u: f64, v: f64) -> f64 {
        let (t, stops) = match self {
            PreparedGradient::Linear { dx, dy, inv_span, stops } => {
                let proj = (u - 0.5) * *dx + (v - 0.5) * *dy;
                ((proj * *inv_span + 0.5).clamp(0.0, 1.0), stops)
            }
            PreparedGradient::Radial { cx, cy, inv_radius, stops } => {
                let d = (u - *cx).hypot(v - *cy);
                ((d * *inv_radius).clamp(0.0, 1.0), stops)
            }
        };
        if stops.is_empty() {
            return 1.0;
        }
        if t <= stops[0].0 {
            return stops[0].1;
        }
        let last = stops[stops.len() - 1];
        if t >= last.0 {
            return last.1;
        }
        for pair in stops.windows(2) {
            let (p0, v0) = pair[0];
            let (p1, v1) = pair[1];
            if t <= p1 {
                let span = p1 - p0;
                if span <= 1e-9 {
                    return v1;
                }
                let f = (t - p0) / span;
                return v0 + (v1 - v0) * f;
            }
        }
        last.1
    }
}

enum PreparedMaskImage {
    Alpha(image::RgbaImage),
    Luma(image::GrayImage),
}

impl PreparedMaskImage {
    fn decode(bytes: &[u8], alpha_mode: bool) -> Option<Self> {
        let img = image::load_from_memory(bytes).ok()?;
        if img.width() == 0 || img.height() == 0 {
            return None;
        }
        if alpha_mode {
            Some(PreparedMaskImage::Alpha(img.to_rgba8()))
        } else {
            Some(PreparedMaskImage::Luma(img.to_luma8()))
        }
    }

    #[inline]
    fn sample(&self, u: f64, v: f64) -> f64 {
        let (mw, mh, raw, stride, ch) = match self {
            PreparedMaskImage::Alpha(img) => {
                (img.width() as usize, img.height() as usize, img.as_raw(), 4usize, 3usize)
            }
            PreparedMaskImage::Luma(img) => {
                (img.width() as usize, img.height() as usize, img.as_raw(), 1usize, 0usize)
            }
        };
        let fx = (u * (mw - 1) as f64).clamp(0.0, (mw - 1) as f64);
        let fy = (v * (mh - 1) as f64).clamp(0.0, (mh - 1) as f64);
        let x0 = fx.floor() as usize;
        let y0 = fy.floor() as usize;
        let x1 = (x0 + 1).min(mw - 1);
        let y1 = (y0 + 1).min(mh - 1);
        let tx = fx - x0 as f64;
        let ty = fy - y0 as f64;
        let at = |x: usize, y: usize| raw[(y * mw + x) * stride + ch] as f64;
        let top = at(x0, y0) + (at(x1, y0) - at(x0, y0)) * tx;
        let bot = at(x0, y1) + (at(x1, y1) - at(x0, y1)) * tx;
        (top + (bot - top) * ty) / 255.0
    }
}

#[inline]
fn smoothstep(t: f64) -> f64 {
    t * t * (3.0 - 2.0 * t)
}

/// Applies an optional filter, optional opacity scaling (`< 1.0`), and optional
/// soft/alpha image mask (edge feathering, linear/radial gradient, external mask
/// image, and invert) to a decoded image.
pub fn apply_image_full(
    img: &DynamicImage,
    f: Option<&Filter>,
    opacity: f64,
    mask: Option<&ResolvedImageMask>,
    mask_bytes: Option<&[u8]>,
) -> DynamicImage {
    let base = apply_image(img, f, opacity);
    let Some(m) = mask.filter(|m| !m.is_empty()) else {
        return base;
    };
    let (w, h) = base.dimensions();
    if w == 0 || h == 0 {
        return base;
    }

    let has_feather = m.feather_x > 0.0 || m.feather_y > 0.0;
    let ellipse_fw = (m.feather_x.max(m.feather_y) * 2.0).clamp(1e-6, 1.0);
    let ellipse_solid = (1.0 - ellipse_fw).powi(2) - 1e-9;
    let grad = m.gradient.as_ref().map(PreparedGradient::from_resolved);
    let ext = if m.mask_src.is_some() {
        mask_bytes.and_then(|b| PreparedMaskImage::decode(b, m.mask_alpha_mode))
    } else {
        None
    };

    let (w, h) = (w as usize, h as usize);
    let inv_w = 1.0 / w as f64;
    let inv_h = 1.0 / h as f64;
    // How far a rectangle's feather lets each place along a side show.
    let along = |t: f64, feather: f64| {
        if feather > 0.0 { smoothstep((t.min(1.0 - t) / feather).clamp(0.0, 1.0)) } else { 1.0 }
    };
    let across: Vec<f64> = (0..w).map(|x| along((x as f64 + 0.5) * inv_w, m.feather_x)).collect();

    // The mask at the middle of a pixel in column `x`, whose row lets `sy` show.
    let eval_mask = |x: usize, v: f64, sy: f64| -> f64 {
        let u = (x as f64 + 0.5) * inv_w;
        let mut mask_val = 1.0f64;
        if has_feather {
            if m.shape_ellipse {
                let (dx, dy) = ((u - 0.5) / 0.5, (v - 0.5) / 0.5);
                // Only near the edge does it take the distance itself.
                let square = dx * dx + dy * dy;
                mask_val *= if square > 1.0 + 1e-9 {
                    0.0
                } else if square < ellipse_solid {
                    1.0
                } else {
                    smoothstep(((1.0 - dx.hypot(dy)) / ellipse_fw).clamp(0.0, 1.0))
                };
            } else {
                mask_val *= across[x] * sy;
            }
        }
        if let Some(g) = &grad {
            mask_val *= g.eval(u, v);
        }
        if let Some(ext_img) = &ext {
            mask_val *= ext_img.sample(u, v);
        }
        if m.invert {
            mask_val = 1.0 - mask_val;
        }
        mask_val.clamp(0.0, 1.0)
    };

    // `raw`'s pixels are `n` bytes each, the last their alpha.
    let fade = |raw: &mut [u8], n: usize| {
        for (y, row) in raw.chunks_exact_mut(w * n).enumerate() {
            let v = (y as f64 + 0.5) * inv_h;
            let sy = along(v, m.feather_y);
            for (x, a) in row.iter_mut().skip(n - 1).step_by(n).enumerate() {
                *a = rounded(*a as f64 * eval_mask(x, v, sy));
            }
        }
    };
    if !base.color().has_color() {
        let mut la = base.into_luma_alpha8();
        fade(&mut la, 2);
        DynamicImage::ImageLumaA8(la)
    } else {
        let mut rgba = base.into_rgba8();
        fade(&mut rgba, 4);
        DynamicImage::ImageRgba8(rgba)
    }
}

/// Encodes `img` to fast PNG bytes (CompressionType::Fast + Sub filter: 3–5× faster than default).
pub fn encode_fast_png(img: &DynamicImage) -> Option<Vec<u8>> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    let mut bytes = Vec::new();
    let enc = PngEncoder::new_with_quality(&mut bytes, CompressionType::Fast, FilterType::Sub);
    img.write_with_encoder(enc).ok()?;
    Some(bytes)
}

/// The picture in `data` (PNG, JPEG, GIF or WebP) with `filter`, optional
/// `opacity < 1.0`, and optional soft/alpha `mask` applied in a single pass.
/// Stays JPEG when the source is an opaque JPEG and no alpha/mask is introduced;
/// otherwise encodes to fast PNG.
pub fn apply_with_mask(
    data: &[u8],
    f: Option<&Filter>,
    opacity: f64,
    mask: Option<&ResolvedImageMask>,
    mask_bytes: Option<&[u8]>,
) -> Option<(Vec<u8>, &'static str)> {
    let (out, jpeg) = toned(data, f, opacity, mask, mask_bytes)?;
    if jpeg {
        Some((crate::jpeg::encode_image(&out, 92).ok()?, "jpg"))
    } else {
        Some((encode_fast_png(&out)?, "png"))
    }
}

/// The pixels `apply_with_mask` encodes, and whether it makes a JPEG of them.
pub(crate) fn toned(
    data: &[u8],
    f: Option<&Filter>,
    opacity: f64,
    mask: Option<&ResolvedImageMask>,
    mask_bytes: Option<&[u8]>,
) -> Option<(DynamicImage, bool)> {
    let format = image::guess_format(data).ok()?;
    let img = image::load_from_memory(data).ok()?;
    let out = apply_image_full(&img, f, opacity, mask, mask_bytes);
    let jpeg = format == image::ImageFormat::Jpeg && !out.color().has_alpha();
    Some((out, jpeg))
}

/// The picture in `data` (PNG, JPEG, GIF or WebP) with `filter` and optional
/// `opacity < 1.0` applied in a single pass.
pub fn apply_with_opacity(data: &[u8], f: Option<&Filter>, opacity: f64) -> Option<(Vec<u8>, &'static str)> {
    apply_with_mask(data, f, opacity, None, None)
}

/// The picture in `data` (PNG, JPEG, GIF or WebP) with the filter applied:
/// its new bytes and their extension. Photographs stay JPEG; anything
/// else becomes PNG (with its transparency kept).
pub fn apply(data: &[u8], f: &Filter) -> Option<(Vec<u8>, &'static str)> {
    apply_with_opacity(data, Some(f), 1.0)
}

/// How much colour a picture holds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Colour {
    /// The share of the picture's visible pixels that are clearly coloured.
    pub share: f64,
    /// The mean chroma of the visible pixels (0–255).
    pub mean: f64,
}

impl Colour {
    /// Coloured enough to matter on a black-ink page: more than a few
    /// pixels of clear colour, or an overall cast (sepia). JPEG noise in a
    /// grey photograph stays below both.
    pub fn is_colour(&self) -> bool {
        self.share > 0.002 || self.mean > 6.0
    }
}

/// Chroma (max − min of R, G, B) above this is clearly a colour.
const CLEAR: u8 = 24;

/// How much colour the pixels of `img` hold, from a sample of at most
/// about 250,000 of them. Fully transparent pixels don't count.
pub fn colour(img: &DynamicImage) -> Colour {
    if !img.color().has_color() {
        return Colour { share: 0.0, mean: 0.0 };
    }
    let (w, h) = img.dimensions();
    let step = ((w as f64 * h as f64 / 250_000.0).sqrt().ceil() as usize).max(1);
    let (w, h) = (w as usize, h as usize);
    let (mut n, mut coloured, mut sum) = (0u64, 0u64, 0u64);
    match img {
        DynamicImage::ImageRgb8(buf) => {
            let raw = buf.as_raw();
            let mut y = 0;
            while y < h {
                let row = y * w * 3;
                let mut x = 0;
                while x < w {
                    let o = row + x * 3;
                    let (r, g, b) = (raw[o], raw[o + 1], raw[o + 2]);
                    let chroma = r.max(g).max(b) - r.min(g).min(b);
                    n += 1;
                    sum += chroma as u64;
                    if chroma > CLEAR {
                        coloured += 1;
                    }
                    x += step;
                }
                y += step;
            }
        }
        DynamicImage::ImageRgba8(buf) => {
            let raw = buf.as_raw();
            let mut y = 0;
            while y < h {
                let row = y * w * 4;
                let mut x = 0;
                while x < w {
                    let o = row + x * 4;
                    if raw[o + 3] > 0 {
                        let (r, g, b) = (raw[o], raw[o + 1], raw[o + 2]);
                        let chroma = r.max(g).max(b) - r.min(g).min(b);
                        n += 1;
                        sum += chroma as u64;
                        if chroma > CLEAR {
                            coloured += 1;
                        }
                    }
                    x += step;
                }
                y += step;
            }
        }
        _ => {
            let mut y = 0u32;
            while (y as usize) < h {
                let mut x = 0u32;
                while (x as usize) < w {
                    let p = img.get_pixel(x, y).0;
                    if p[3] > 0 {
                        let chroma = p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]);
                        n += 1;
                        sum += chroma as u64;
                        if chroma > CLEAR {
                            coloured += 1;
                        }
                    }
                    x += step as u32;
                }
                y += step as u32;
            }
        }
    }
    if n == 0 {
        return Colour { share: 0.0, mean: 0.0 };
    }
    Colour { share: coloured as f64 / n as f64, mean: sum as f64 / n as f64 }
}

/// Whether a flat colour (red, green, blue in 0–1) is a colour rather than
/// a grey.
pub fn is_chromatic(r: f32, g: f32, b: f32) -> bool {
    let (hi, lo) = (r.max(g).max(b), r.min(g).min(b));
    hi - lo > 0.02
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_identity_curve_keeps_every_tone() {
        let lut = curve(&Filter::default());
        assert!(lut.iter().enumerate().all(|(i, v)| *v as usize == i));
    }

    #[test]
    fn contrast_steepens_the_middle_and_keeps_the_ends() {
        let lut = curve(&Filter { gray: true, contrast: Some(5.0), ..Filter::default() });
        assert_eq!((lut[0], lut[255]), (0, 255));
        assert!(lut[64] < 64 && lut[192] > 192, "{} {}", lut[64], lut[192]);
        assert!((lut[128] as i32 - 128).abs() <= 1);
    }

    #[test]
    fn levels_clip_to_black_and_white() {
        let lut = curve(&Filter { black: Some(0.1), white: Some(0.9), ..Filter::default() });
        assert_eq!(lut[20], 0);
        assert_eq!(lut[240], 255);
    }

    #[test]
    fn a_colour_picture_turns_grey_and_measures_as_grey() {
        let mut img = image::RgbImage::new(40, 20);
        for (x, _, p) in img.enumerate_pixels_mut() {
            p.0 = if x < 20 { [200, 30, 30] } else { [30, 160, 220] };
        }
        let mut png = Vec::new();
        DynamicImage::ImageRgb8(img.clone()).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        assert!(colour(&DynamicImage::ImageRgb8(img)).is_colour());
        let (out, ext) = apply(&png, &Filter { gray: true, ..Filter::default() }).unwrap();
        assert_eq!(ext, "png");
        let back = image::load_from_memory(&out).unwrap();
        assert!(!back.color().has_color());
        assert!(!colour(&back).is_colour());
        // Rec. 709: the red half is darker than the blue one.
        let g = back.to_luma8();
        assert!(g.get_pixel(5, 5).0[0] < g.get_pixel(30, 5).0[0]);
    }

    fn solid_rgb(w: u32, h: u32) -> DynamicImage {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb([180, 120, 60]));
        DynamicImage::ImageRgb8(img)
    }

    #[test]
    fn many_lumas_at_once_are_the_same_lumas() {
        // Every value of blue under a good part of the others, where sums that end in a half are.
        let pixels: Vec<[u8; 3]> = (0..=255).step_by(5).flat_map(|r| (0..=255).step_by(3).flat_map(move |g| (0..=255).map(move |b| [r, g, b]))).collect();
        let mut out = vec![0; pixels.len()];
        lumas::<3>(pixels.as_flattened(), &mut out);
        let mut halves = 0;
        for ([r, g, b], out) in pixels.into_iter().zip(out) {
            assert_eq!(out, luma(r, g, b), "{r} {g} {b}");
            halves += ((2126 * r as u32 + 7152 * g as u32 + 722 * b as u32) % 10_000 == 5000) as u32;
        }
        assert!(halves > 100, "{halves}");
    }

    #[test]
    fn a_value_is_rounded_as_the_language_rounds_it() {
        let below = |v: f64| f64::from_bits(v.to_bits() - 1);
        for v in (0..=510).map(|v| v as f64 / 2.0).flat_map(|v| [v, below(v.max(1e-300)), (v + 1e-13).min(255.0)]) {
            assert_eq!(rounded(v), v.round() as u8, "{v}");
        }
        assert_eq!(rounded(f64::NAN), 0);
    }

    #[test]
    fn feathered_rect_and_ellipse_masks_fade_smoothly_to_edges() {
        let img = solid_rgb(100, 100);
        let rect_mask = ResolvedImageMask {
            feather_x: 0.25,
            feather_y: 0.25,
            shape_ellipse: false,
            ..Default::default()
        };
        let out = apply_image_full(&img, None, 1.0, Some(&rect_mask), None).to_rgba8();
        assert_eq!(out.get_pixel(50, 50).0[3], 255);
        assert!(out.get_pixel(0, 50).0[3] < 10);
        assert!(out.get_pixel(50, 0).0[3] < 10);
        assert!(out.get_pixel(12, 50).0[3] > 100 && out.get_pixel(12, 50).0[3] < 155);

        let ellipse_mask = ResolvedImageMask {
            feather_x: 0.2,
            feather_y: 0.2,
            shape_ellipse: true,
            ..Default::default()
        };
        let eout = apply_image_full(&img, None, 1.0, Some(&ellipse_mask), None).to_rgba8();
        assert_eq!(eout.get_pixel(50, 50).0[3], 255);
        assert_eq!(eout.get_pixel(0, 0).0[3], 0);
        assert!(eout.get_pixel(2, 50).0[3] < 30);
    }

    #[test]
    fn linear_and_radial_gradient_masks_support_alpha_and_luma_stops() {
        let img = solid_rgb(100, 100);

        // Linear 0 deg (left -> right) using alpha stops.
        let lin_alpha = ResolvedImageMask {
            gradient: Some(ResolvedMaskGradient::Linear {
                angle_deg: 0.0,
                stops: vec![([255, 255, 255, 255], 0.0), ([255, 255, 255, 0], 1.0)],
            }),
            ..Default::default()
        };
        let out = apply_image_full(&img, None, 1.0, Some(&lin_alpha), None).to_rgba8();
        assert!(out.get_pixel(0, 50).0[3] > 250);
        assert!((out.get_pixel(50, 50).0[3] as i32 - 127).abs() <= 2);
        assert!(out.get_pixel(99, 50).0[3] < 5);

        // Linear 90 deg (top -> bottom) using opaque luminance stops.
        let lin_luma = ResolvedImageMask {
            gradient: Some(ResolvedMaskGradient::Linear {
                angle_deg: 90.0,
                stops: vec![([0, 0, 0, 255], 0.0), ([255, 255, 255, 255], 1.0)],
            }),
            ..Default::default()
        };
        let lout = apply_image_full(&img, None, 1.0, Some(&lin_luma), None).to_rgba8();
        assert!(lout.get_pixel(50, 0).0[3] < 5);
        assert!(lout.get_pixel(50, 99).0[3] > 250);

        // Radial gradient opaque at center, transparent at outer edge.
        let radial = ResolvedImageMask {
            gradient: Some(ResolvedMaskGradient::Radial {
                center: (0.5, 0.5),
                radius: 0.5,
                stops: vec![([255, 255, 255, 255], 0.0), ([0, 0, 0, 255], 1.0)],
            }),
            ..Default::default()
        };
        let rout = apply_image_full(&img, None, 1.0, Some(&radial), None).to_rgba8();
        assert!(rout.get_pixel(50, 50).0[3] > 245);
        assert_eq!(rout.get_pixel(0, 0).0[3], 0);
    }

    #[test]
    fn external_mask_image_and_invert() {
        let img = solid_rgb(40, 20);
        // 4x2 external mask: left half black/transparent, right half white/opaque.
        let mut ext_luma = image::RgbImage::new(4, 2);
        for (x, _, p) in ext_luma.enumerate_pixels_mut() {
            p.0 = if x < 2 { [0, 0, 0] } else { [255, 255, 255] };
        }
        let ext_luma_png = encode_fast_png(&DynamicImage::ImageRgb8(ext_luma)).unwrap();

        let mask = ResolvedImageMask {
            mask_src: Some("mask.png".into()),
            mask_alpha_mode: false,
            invert: false,
            ..Default::default()
        };
        let out = apply_image_full(&img, None, 1.0, Some(&mask), Some(&ext_luma_png)).to_rgba8();
        assert!(out.get_pixel(2, 10).0[3] < 5);
        assert!(out.get_pixel(37, 10).0[3] > 250);

        // Invert swaps opaque and transparent sides.
        let inv_mask = ResolvedImageMask { invert: true, ..mask };
        let inv_out = apply_image_full(&img, None, 1.0, Some(&inv_mask), Some(&ext_luma_png)).to_rgba8();
        assert!(inv_out.get_pixel(2, 10).0[3] > 250);
        assert!(inv_out.get_pixel(37, 10).0[3] < 5);

        // Alpha mode reads alpha channel of external RGBA mask.
        let mut ext_alpha = image::RgbaImage::new(4, 2);
        for (x, _, p) in ext_alpha.enumerate_pixels_mut() {
            p.0 = [0, 0, 0, if x < 2 { 255 } else { 0 }];
        }
        let ext_alpha_png = encode_fast_png(&DynamicImage::ImageRgba8(ext_alpha)).unwrap();
        let alpha_mask = ResolvedImageMask {
            mask_src: Some("alpha.png".into()),
            mask_alpha_mode: true,
            ..Default::default()
        };
        let aout = apply_image_full(&img, None, 1.0, Some(&alpha_mask), Some(&ext_alpha_png)).to_rgba8();
        assert!(aout.get_pixel(2, 10).0[3] > 250);
        assert!(aout.get_pixel(37, 10).0[3] < 5);

        // apply_with_mask turns an opaque JPEG into a PNG when a mask is present.
        let mut jpg = Vec::new();
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 90);
        img.write_with_encoder(enc).unwrap();
        let (masked_bytes, ext) =
            apply_with_mask(&jpg, None, 1.0, Some(&alpha_mask), Some(&ext_alpha_png)).unwrap();
        assert_eq!(ext, "png");
        assert!(image::load_from_memory(&masked_bytes).unwrap().color().has_alpha());
    }
}
