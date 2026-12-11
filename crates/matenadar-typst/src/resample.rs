//! Deterministic image downsampling: separable Lanczos-3 over premultiplied
//! sRGB samples using IEEE-754 arithmetic and `libm`, so native and WebAssembly
//! builds emit bit-identical pixels.
//!
//! Adapted from `recto-resample` and wired as a post-layout PDF export pass so
//! oversized 4K photos placed in small frames shrink cleanly to `max_ppi`
//! without affecting SVGs, images already below `max_ppi`, or interactive edit
//! latency.

use std::collections::{HashMap, HashSet};
use std::f64::consts::PI;
use std::sync::{Mutex, OnceLock};

use image::DynamicImage;
#[cfg(not(target_arch = "wasm32"))]
use rayon::prelude::*;
use typst::foundations::{Bytes, Smart};
use typst::layout::{Frame, FrameItem};
use typst::model::Document as _;
use typst::visualize::{ExchangeFormat, Image, ImageKind, RasterFormat, RasterImage};
use typst_layout::PagedDocument;

const LOBES: f64 = 3.0;

/// Bounded cache of processed images across exports: `(src_hash, target_w, target_h, jpeg_quality) -> (bytes, is_jpeg)`.
type CacheKey = (u128, u32, u32, Option<u8>);
type CacheEntry = (CacheKey, Bytes, bool);
const RESAMPLE_CACHE_BYTES: usize = 128 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SampleBuf {
    Eight(Vec<u8>),
    Sixteen(Vec<u16>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub channels: usize,
    pub samples: SampleBuf,
}

impl Pixels {
    pub fn has_alpha(&self) -> bool {
        self.channels == 2 || self.channels == 4
    }
}

/// Resamples the window `[x0, y0, x1, y1]` of `src` to `size` pixels using
/// separable Lanczos-3 over premultiplied encoded samples.
pub fn resample(src: &Pixels, window: [f64; 4], size: (u32, u32)) -> Pixels {
    let (ow, oh) = (size.0 as usize, size.1 as usize);
    let n = src.channels;
    let across = Weights::new(src.width as usize, window[0], window[2], ow);
    let down = Weights::new(src.height as usize, window[1], window[3], oh);
    let (x0, x1) = across.span();
    let (y0, y1) = down.span();

    let mut rows = vec![0f32; (y1 - y0) * ow * n];
    let mut line = vec![0f32; (x1 - x0) * n];
    for (r, out) in rows.chunks_exact_mut(ow * n).enumerate() {
        unpack(src, y0 + r, x0, x1, &mut line);
        match n {
            1 => across.apply::<1>(&line, out),
            2 => across.apply::<2>(&line, out),
            3 => across.apply::<3>(&line, out),
            _ => across.apply::<4>(&line, out),
        }
    }

    let sixteen = matches!(src.samples, SampleBuf::Sixteen(_));
    let mut out8 = Vec::new();
    let mut out16 = Vec::new();
    if sixteen {
        out16.reserve_exact(oh * ow * n);
    } else {
        out8.reserve_exact(oh * ow * n);
    }
    let mut acc = vec![0f32; ow * n];
    for o in 0..oh {
        acc.fill(0.0);
        let (start, taps) = down.taps(o);
        let band = &rows[start * ow * n..(start + taps.len()) * ow * n];
        for (&w, row) in taps.iter().zip(band.chunks_exact(ow * n)) {
            for (a, v) in acc.iter_mut().zip(row) {
                *a += w * v;
            }
        }
        if sixteen {
            encode_row(&acc, n, src.has_alpha(), |v| {
                out16.push((v * 65535.0 + 0.5) as u16)
            });
        } else {
            encode_row(&acc, n, src.has_alpha(), |v| {
                out8.push((v * 255.0 + 0.5) as u8)
            });
        }
    }
    Pixels {
        width: size.0,
        height: size.1,
        channels: n,
        samples: if sixteen { SampleBuf::Sixteen(out16) } else { SampleBuf::Eight(out8) },
    }
}

fn unpack(src: &Pixels, y: usize, x0: usize, x1: usize, line: &mut [f32]) {
    let n = src.channels;
    let alpha = src.has_alpha();
    let colours = if alpha { n - 1 } else { n };
    let start = (y * src.width as usize + x0) * n;
    let end = (y * src.width as usize + x1) * n;
    match &src.samples {
        SampleBuf::Eight(s) => {
            for (px, out) in s[start..end].chunks_exact(n).zip(line.chunks_exact_mut(n)) {
                let a = if alpha { f32::from(px[n - 1]) / 255.0 } else { 1.0 };
                for c in 0..colours {
                    out[c] = f32::from(px[c]) / 255.0 * a;
                }
                if alpha {
                    out[n - 1] = a;
                }
            }
        }
        SampleBuf::Sixteen(s) => {
            for (px, out) in s[start..end].chunks_exact(n).zip(line.chunks_exact_mut(n)) {
                let a = if alpha { f32::from(px[n - 1]) / 65535.0 } else { 1.0 };
                for c in 0..colours {
                    out[c] = f32::from(px[c]) / 65535.0 * a;
                }
                if alpha {
                    out[n - 1] = a;
                }
            }
        }
    }
}

#[inline(always)]
fn encode_row(acc: &[f32], n: usize, alpha: bool, mut emit: impl FnMut(f32)) {
    let colours = if alpha { n - 1 } else { n };
    for px in acc.chunks_exact(n) {
        let a = if alpha { px[n - 1].clamp(0.0, 1.0) } else { 1.0 };
        for &c in &px[..colours] {
            let v = if !alpha {
                c
            } else if a > 0.0 {
                c / a
            } else {
                0.0
            };
            emit(v.clamp(0.0, 1.0));
        }
        if alpha {
            emit(a);
        }
    }
}

struct Weights {
    first: usize,
    last: usize,
    starts: Vec<usize>,
    offsets: Vec<usize>,
    values: Vec<f32>,
}

impl Weights {
    fn new(input: usize, from: f64, to: f64, output: usize) -> Self {
        let first = (from.floor().max(0.0) as usize).min(input - 1);
        let last = (to.ceil() as usize).clamp(first + 1, input);
        let start = from - first as f64;
        let scale = (to - from) / output as f64;
        let widen = scale.max(1.0);
        let radius = LOBES * widen;
        let available = last - first;
        let mut w = Weights {
            first,
            last,
            starts: Vec::with_capacity(output),
            offsets: Vec::with_capacity(output + 1),
            values: Vec::new(),
        };
        w.offsets.push(0);
        let mut taps = Vec::new();
        for i in 0..output {
            let centre = start + (i as f64 + 0.5) * scale;
            let lo = ((centre - radius).floor().max(0.0) as usize).min(available - 1);
            let hi = ((centre + radius).ceil() as usize).clamp(lo + 1, available);
            taps.clear();
            taps.extend((lo..hi).map(|j| lanczos((j as f64 + 0.5 - centre) / widen)));
            let sum: f64 = taps.iter().sum();
            w.starts.push(lo);
            if sum.abs() > 1e-9 {
                w.values.extend(taps.iter().map(|t| (t / sum) as f32));
            } else {
                let nearest = (centre.floor().max(0.0) as usize).clamp(lo, hi - 1);
                w.values.extend((lo..hi).map(|j| if j == nearest { 1.0 } else { 0.0 }));
            }
            w.offsets.push(w.values.len());
        }
        w
    }

    fn span(&self) -> (usize, usize) {
        (self.first, self.last)
    }

    #[inline(always)]
    fn taps(&self, i: usize) -> (usize, &[f32]) {
        (self.starts[i], &self.values[self.offsets[i]..self.offsets[i + 1]])
    }

    #[inline(always)]
    fn apply<const N: usize>(&self, line: &[f32], out: &mut [f32]) {
        let (line, _) = line.as_chunks::<N>();
        for (i, dst) in out.as_chunks_mut::<N>().0.iter_mut().enumerate() {
            let (start, taps) = self.taps(i);
            let mut acc = [0f32; N];
            for (&w, px) in taps.iter().zip(&line[start..start + taps.len()]) {
                for c in 0..N {
                    acc[c] += w * px[c];
                }
            }
            *dst = acc;
        }
    }
}

fn lanczos(t: f64) -> f64 {
    if t == 0.0 {
        return 1.0;
    }
    if t.abs() >= LOBES {
        return 0.0;
    }
    let x = PI * t;
    LOBES * libm::sin(x) * libm::sin(x / LOBES) / (x * x)
}

/// Returns `true` when every pixel in `img` is completely opaque, even if its
/// pixel format carries an alpha channel (e.g. an RGBA PNG with alpha == 255).
pub fn is_effectively_opaque(img: &DynamicImage) -> bool {
    match img {
        DynamicImage::ImageRgba8(buf) => buf.as_raw().chunks_exact(4).all(|px| px[3] == 255),
        DynamicImage::ImageLumaA8(buf) => buf.as_raw().chunks_exact(2).all(|px| px[1] == 255),
        DynamicImage::ImageRgba16(buf) => buf.as_raw().chunks_exact(4).all(|px| px[3] == u16::MAX),
        DynamicImage::ImageLumaA16(buf) => buf.as_raw().chunks_exact(2).all(|px| px[1] == u16::MAX),
        DynamicImage::ImageRgba32F(buf) => buf.as_raw().chunks_exact(4).all(|px| px[3] >= 1.0),
        _ => true,
    }
}

/// Downsamples every oversized raster image in `doc` so its effective resolution
/// at its placed size does not exceed `max_ppi`. SVGs and images already at or
/// below `max_ppi` are left untouched.
pub fn downsample_document(doc: PagedDocument, max_ppi: f32) -> PagedDocument {
    downsample_document_with_options(doc, Some(max_ppi), None)
}

/// Downsamples oversized raster images to `max_ppi` and/or re-encodes opaque
/// color rasters as DCT JPEG at `jpeg_quality` when smaller. Deduplicates
/// repeated images across pages and runs in parallel on native targets.
pub fn downsample_document_with_options(
    doc: PagedDocument,
    max_ppi: Option<f32>,
    jpeg_quality: Option<u8>,
) -> PagedDocument {
    let valid_ppi = max_ppi.filter(|v| v.is_finite() && *v > 0.0).map(|v| v as f64);
    let quality = jpeg_quality.map(|q| q.clamp(1, 100));
    if valid_ppi.is_none() && quality.is_none() {
        return doc;
    }

    let mut work: Vec<(CacheKey, RasterImage, (u32, u32))> = Vec::new();
    let mut seen: HashSet<CacheKey> = HashSet::new();
    for page in doc.pages() {
        collect_frame(&page.frame, valid_ppi, quality, &mut seen, &mut work);
    }
    if work.is_empty() {
        return doc;
    }

    #[cfg(not(target_arch = "wasm32"))]
    let computed: Vec<(CacheKey, RasterImage)> = work
        .into_par_iter()
        .filter_map(|(key, raster, target)| {
            process_raster(&raster, target, quality).map(|next| (key, next))
        })
        .collect();

    #[cfg(target_arch = "wasm32")]
    let computed: Vec<(CacheKey, RasterImage)> = work
        .into_iter()
        .filter_map(|(key, raster, target)| {
            process_raster(&raster, target, quality).map(|next| (key, next))
        })
        .collect();

    if computed.is_empty() {
        return doc;
    }
    let replaced: HashMap<CacheKey, RasterImage> = computed.into_iter().collect();
    let mut pages = doc.pages().to_vec();
    let mut changed = false;
    for page in &mut pages {
        changed |= apply_frame(&mut page.frame, valid_ppi, quality, &replaced);
    }
    if !changed {
        return doc;
    }
    PagedDocument::new(pages.into_iter().collect(), doc.info().clone())
}

fn target_for_image(
    raster: &RasterImage,
    draw_w_pt: f64,
    draw_h_pt: f64,
    max_ppi: Option<f64>,
    jpeg_quality: Option<u8>,
) -> Option<(u32, u32)> {
    let (rw, rh) = (raster.width(), raster.height());
    if rw == 0 || rh == 0 {
        return None;
    }
    if let Some(ppi) = max_ppi {
        let w_in = draw_w_pt / 72.0;
        let h_in = draw_h_pt / 72.0;
        if w_in > 0.0 && h_in > 0.0 {
            let tw = (w_in * ppi).ceil().max(1.0) as u32;
            let th = (h_in * ppi).ceil().max(1.0) as u32;
            if rw > tw || rh > th {
                return Some((tw.min(rw), th.min(rh)));
            }
        }
    }
    if jpeg_quality.is_some()
        && !matches!(raster.format(), RasterFormat::Exchange(ExchangeFormat::Jpg))
        && rw >= 64
        && rh >= 64
    {
        return Some((rw, rh));
    }
    None
}

fn collect_frame(
    frame: &Frame,
    max_ppi: Option<f64>,
    jpeg_quality: Option<u8>,
    seen: &mut HashSet<CacheKey>,
    work: &mut Vec<(CacheKey, RasterImage, (u32, u32))>,
) {
    for (_, item) in frame.items() {
        match item {
            FrameItem::Group(g) => collect_frame(&g.frame, max_ppi, jpeg_quality, seen, work),
            FrameItem::Image(img, draw_size, _) => {
                if let ImageKind::Raster(raster) = img.kind()
                    && let Some(target) = target_for_image(
                        raster,
                        draw_size.x.to_pt(),
                        draw_size.y.to_pt(),
                        max_ppi,
                        jpeg_quality,
                    )
                {
                    let key = (typst::utils::hash128(raster.data()), target.0, target.1, jpeg_quality);
                    if seen.insert(key) {
                        work.push((key, raster.clone(), target));
                    }
                }
            }
            _ => {}
        }
    }
}

fn apply_frame(
    frame: &mut Frame,
    max_ppi: Option<f64>,
    jpeg_quality: Option<u8>,
    replaced: &HashMap<CacheKey, RasterImage>,
) -> bool {
    let mut changed = false;
    frame.retain(|item| {
        match item {
            FrameItem::Group(g) => {
                changed |= apply_frame(&mut g.frame, max_ppi, jpeg_quality, replaced);
            }
            FrameItem::Image(img, draw_size, _) => {
                if let ImageKind::Raster(raster) = img.kind()
                    && let Some(target) = target_for_image(
                        raster,
                        draw_size.x.to_pt(),
                        draw_size.y.to_pt(),
                        max_ppi,
                        jpeg_quality,
                    )
                {
                    let key = (typst::utils::hash128(raster.data()), target.0, target.1, jpeg_quality);
                    if let Some(next_raster) = replaced.get(&key) {
                        *img = Image::new(next_raster.clone(), img.alt().map(Into::into), img.scaling());
                        changed = true;
                    }
                }
            }
            _ => {}
        }
        true
    });
    changed
}

static CACHE: OnceLock<Mutex<Vec<CacheEntry>>> = OnceLock::new();

/// Clears cached resampled images (called by `evict_cache`).
pub fn clear_cache() {
    if let Some(cache) = CACHE.get()
        && let Ok(mut guard) = cache.lock()
    {
        guard.clear();
        guard.shrink_to_fit();
    }
}

fn process_raster(
    raster: &RasterImage,
    target: (u32, u32),
    jpeg_quality: Option<u8>,
) -> Option<RasterImage> {
    let raw = raster.data();
    let key: CacheKey = (typst::utils::hash128(raw), target.0, target.1, jpeg_quality);
    let cache = CACHE.get_or_init(Default::default);
    if let Some((_, bytes, is_jpg)) = cache.lock().ok()?.iter().find(|(k, _, _)| *k == key).cloned() {
        let fmt = if is_jpg { ExchangeFormat::Jpg } else { ExchangeFormat::Png };
        return RasterImage::new(bytes, fmt, raster.icc().cloned().map(Smart::Custom).unwrap_or(Smart::Auto)).ok();
    }

    // Reuse Typst's already-decoded DynamicImage instead of re-decoding `raw`.
    let dyn_img = raster.dynamic();
    let (w, h) = (dyn_img.width(), dyn_img.height());
    if w == 0 || h == 0 {
        return None;
    }
    let needs_resize = w > target.0 || h > target.1;
    let is_gray = !dyn_img.color().has_color();
    let real_alpha = dyn_img.color().has_alpha() && !is_effectively_opaque(dyn_img);
    let was_jpg = matches!(raster.format(), RasterFormat::Exchange(ExchangeFormat::Jpg));

    let out_img = if needs_resize {
        let src = match (is_gray, real_alpha) {
            (true, false) => Pixels { width: w, height: h, channels: 1, samples: SampleBuf::Eight(dyn_img.to_luma8().into_raw()) },
            (true, true) => Pixels { width: w, height: h, channels: 2, samples: SampleBuf::Eight(dyn_img.to_luma_alpha8().into_raw()) },
            (false, false) => Pixels { width: w, height: h, channels: 3, samples: SampleBuf::Eight(dyn_img.to_rgb8().into_raw()) },
            (false, true) => Pixels { width: w, height: h, channels: 4, samples: SampleBuf::Eight(dyn_img.to_rgba8().into_raw()) },
        };
        let resampled = resample(&src, [0.0, 0.0, w as f64, h as f64], target);
        let SampleBuf::Eight(buf) = resampled.samples else { return None };
        match resampled.channels {
            1 => DynamicImage::ImageLuma8(image::GrayImage::from_raw(target.0, target.1, buf)?),
            2 => DynamicImage::ImageLumaA8(image::GrayAlphaImage::from_raw(target.0, target.1, buf)?),
            3 => DynamicImage::ImageRgb8(image::RgbImage::from_raw(target.0, target.1, buf)?),
            _ => DynamicImage::ImageRgba8(image::RgbaImage::from_raw(target.0, target.1, buf)?),
        }
    } else {
        // Not resizing: only convert non-JPEG opaque color images when jpeg_quality is set.
        if jpeg_quality.is_none() || was_jpg || is_gray || real_alpha {
            return None;
        }
        DynamicImage::ImageRgb8(dyn_img.to_rgb8())
    };

    let want_jpg = !real_alpha
        && ((was_jpg && needs_resize)
            || (jpeg_quality.is_some() && !is_gray && target.0 >= 64 && target.1 >= 64));
    let mut encoded = Vec::new();
    let fmt = if want_jpg {
        let q = jpeg_quality.unwrap_or(90);
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, q);
        out_img.write_with_encoder(enc).ok()?;
        if !needs_resize && encoded.len() >= raw.len() {
            return None;
        }
        ExchangeFormat::Jpg
    } else {
        encoded = crate::tone::encode_fast_png(&out_img)?;
        ExchangeFormat::Png
    };
    let bytes = Bytes::new(encoded);
    let next = RasterImage::new(bytes.clone(), fmt, raster.icc().cloned().map(Smart::Custom).unwrap_or(Smart::Auto)).ok()?;
    if let Ok(mut c) = cache.lock() {
        c.push((key, bytes, want_jpg));
        let mut total: usize = c.iter().map(|e| e.1.len()).sum();
        while total > RESAMPLE_CACHE_BYTES && c.len() > 1 {
            total -= c.remove(0).1.len();
        }
    }
    Some(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lanczos_keeps_flat_colour_and_premultiplies_alpha() {
        let src = Pixels {
            width: 64,
            height: 48,
            channels: 3,
            samples: SampleBuf::Eight([200u8, 30, 117].repeat(64 * 48)),
        };
        let out = resample(&src, [0.0, 0.0, 64.0, 48.0], (16, 12));
        let SampleBuf::Eight(s) = out.samples else { panic!() };
        assert!(s.chunks_exact(3).all(|p| p == [200, 30, 117]));
    }

    #[test]
    fn effectively_opaque_distinguishes_real_transparency() {
        let opaque = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 20, 30, 255])));
        assert!(is_effectively_opaque(&opaque));
        let mut translucent_buf = image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 20, 30, 255]));
        translucent_buf.put_pixel(3, 3, image::Rgba([10, 20, 30, 128]));
        let translucent = DynamicImage::ImageRgba8(translucent_buf);
        assert!(!is_effectively_opaque(&translucent));
    }
}
