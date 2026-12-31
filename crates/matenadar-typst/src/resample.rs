//! Deterministic image downsampling: separable Lanczos-3 over premultiplied
//! sRGB samples using IEEE-754 arithmetic and `libm`, so native and WebAssembly
//! builds emit bit-identical pixels.
//!
//! Adapted from `recto-resample` and wired as a post-layout PDF export pass so
//! oversized 4K photos placed in small frames shrink cleanly to `max_ppi`
//! without affecting SVGs, images already below `max_ppi`, or interactive edit
//! latency.

use std::borrow::Cow;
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

use crate::lazy_images::{BARE, for_pdf};
use crate::scale::Sample;

const LOBES: f64 = 3.0;

/// Bounded cache of processed images across exports: `(src_hash, target_w, target_h, jpeg_quality) -> (data, format)`.
type CacheKey = (u128, u32, u32, Option<u8>);
type CacheEntry = (CacheKey, Bytes, RasterFormat);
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
        has_alpha(self.channels)
    }
}

/// Resamples the window `[x0, y0, x1, y1]` of `src` to `size` pixels using
/// separable Lanczos-3 over premultiplied encoded samples.
pub fn resample(src: &Pixels, window: [f64; 4], size: (u32, u32)) -> Pixels {
    let from = (src.width as usize, src.height as usize);
    let to = (size.0 as usize, size.1 as usize);
    let samples = match &src.samples {
        SampleBuf::Eight(s) => SampleBuf::Eight(resampled(s, src.channels, from, window, to)),
        SampleBuf::Sixteen(s) => SampleBuf::Sixteen(resampled(s, src.channels, from, window, to)),
    };
    Pixels { width: size.0, height: size.1, channels: src.channels, samples }
}

/// `img` resampled to `size` pixels at eight bits a channel: grey if it is grey, and with
/// its alpha channel only if `alpha` says that there is something to see through.
pub(crate) fn resize(img: &DynamicImage, alpha: bool, size: (u32, u32)) -> Option<DynamicImage> {
    let colour = img.color().has_color();
    let pixels: Cow<[u8]> = match (img, colour, alpha) {
        (DynamicImage::ImageLuma8(p), _, false) => Cow::Borrowed(p),
        (DynamicImage::ImageLumaA8(p), _, true) => Cow::Borrowed(p),
        (DynamicImage::ImageRgb8(p), _, false) => Cow::Borrowed(p),
        (DynamicImage::ImageRgba8(p), _, true) => Cow::Borrowed(p),
        (_, false, false) => Cow::Owned(img.to_luma8().into_raw()),
        (_, false, true) => Cow::Owned(img.to_luma_alpha8().into_raw()),
        (_, true, false) => Cow::Owned(img.to_rgb8().into_raw()),
        (_, true, true) => Cow::Owned(img.to_rgba8().into_raw()),
    };
    let channels = if colour { 3 } else { 1 } + usize::from(alpha);
    let window = [0.0, 0.0, img.width() as f64, img.height() as f64];
    let from = (img.width() as usize, img.height() as usize);
    let out = resampled(&pixels, channels, from, window, (size.0 as usize, size.1 as usize));
    Some(match channels {
        1 => image::GrayImage::from_raw(size.0, size.1, out)?.into(),
        2 => image::GrayAlphaImage::from_raw(size.0, size.1, out)?.into(),
        3 => image::RgbImage::from_raw(size.0, size.1, out)?.into(),
        _ => image::RgbaImage::from_raw(size.0, size.1, out)?.into(),
    })
}

fn resampled<S: Sample>(
    pixels: &[S],
    channels: usize,
    from: (usize, usize),
    window: [f64; 4],
    to: (usize, usize),
) -> Vec<S> {
    match channels {
        1 => passes::<S, 1, 16, 16>(pixels, from, window, to),
        2 => passes::<S, 2, 8, 16>(pixels, from, window, to),
        3 => passes::<S, 3, 8, 24>(pixels, from, window, to),
        _ => passes::<S, 4, 4, 16>(pixels, from, window, to),
    }
}

/// Both passes over pixels of `N` channels: across, `ROWS` rows at a time whose channels fill
/// `LANES` lanes, then down. Each value is summed up in the order of its pixels, as if alone.
fn passes<S: Sample, const N: usize, const ROWS: usize, const LANES: usize>(
    pixels: &[S],
    from: (usize, usize),
    window: [f64; 4],
    to: (usize, usize),
) -> Vec<S> {
    const { assert!(N * ROWS == LANES) };
    let across = Weights::new(from.0, window[0], window[2], to.0);
    let down = Weights::new(from.1, window[1], window[3], to.1);
    let (x0, x1) = across.span();
    let (y0, y1) = down.span();
    let stride = N * to.0;
    let mut out = vec![S::default(); stride * to.1];

    // The rows of the result from `first` on.
    let work = |first: usize, out: &mut [S]| {
        // The rows from `base` to `end`, resampled across: those the current one of the result
        // is made of, and room to go on for a while before they are moved to the front.
        let taps = (first..first + out.len() / stride).map(|o| down.taps(o).1.len()).max().unwrap_or(0);
        let room = 2 * (taps + ROWS);
        let mut rows = vec![0f32; room * stride];
        let (mut base, mut end) = (0, 0);
        let mut lanes = vec![[0f32; LANES]; x1 - x0];
        let mut sums = vec![0f32; stride];
        for (o, out) in out.chunks_exact_mut(stride).enumerate() {
            let (start, weights) = down.taps(first + o);
            if start < base || start > end {
                (base, end) = (start, start);
            }
            while end < start + weights.len() {
                if end - base + ROWS > room {
                    rows.copy_within((start - base) * stride..(end - base) * stride, 0);
                    base = start;
                }
                // Below the last row, that one again: nothing is made of it.
                let row = |r: usize| &pixels[((y0 + end + r).min(y1 - 1) * from.0 + x0) * N..][..(x1 - x0) * N];
                unpack::<S, N, ROWS, LANES>(std::array::from_fn(row), &mut lanes);
                let mut into = rows[(end - base) * stride..].chunks_exact_mut(stride);
                let mut into: [&mut [[f32; N]]; ROWS] =
                    std::array::from_fn(|_| into.next().expect("room for more rows").as_chunks_mut().0);
                for x in 0..to.0 {
                    let (start, weights) = across.taps(x);
                    let sums = crate::scale::sum(&lanes[start..][..weights.len()], weights);
                    for (row, px) in into.iter_mut().zip(sums.as_chunks().0) {
                        row[x] = *px;
                    }
                }
                end += ROWS;
            }
            crate::scale::add(&mut sums, weights, |i| &rows[(start - base + i) * stride..][..stride]);
            encode::<S, N>(&sums, out);
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
        // Each part starts with some rows that the one before it had as well: few, large parts.
        let part = to.1.div_ceil(rayon::current_num_threads()).max(64);
        out.par_chunks_mut(part * stride).enumerate().for_each(|(i, out)| work(i * part, out));
    }
    #[cfg(target_arch = "wasm32")]
    work(0, &mut out);
    out
}

/// Rows of samples side by side, as values from 0 to 1, colours times their alpha.
#[inline(never)]
fn unpack<S: Sample, const N: usize, const ROWS: usize, const LANES: usize>(
    rows: [&[S]; ROWS],
    lanes: &mut [[f32; LANES]],
) {
    let rows = rows.map(|row| &row.as_chunks::<N>().0[..lanes.len()]);
    for (x, lanes) in lanes.iter_mut().enumerate() {
        let mut samples = [S::default(); LANES];
        for (px, row) in samples.as_chunks_mut().0.iter_mut().zip(rows) {
            *px = row[x];
        }
        for (lane, sample) in lanes.iter_mut().zip(samples) {
            let value: f32 = sample.into();
            *lane = value / S::MAX;
        }
        if has_alpha(N) {
            for px in lanes.as_chunks_mut::<N>().0 {
                for c in 0..N - 1 {
                    px[c] *= px[N - 1];
                }
            }
        }
    }
}

/// A row of sums as samples, colours without their alpha.
#[inline(never)]
fn encode<S: Sample, const N: usize>(sums: &[f32], out: &mut [S]) {
    let sample = |value: f32| S::whole((value.clamp(0.0, 1.0) * S::MAX + 0.5) as i32);
    if has_alpha(N) {
        for (px, out) in sums.as_chunks::<N>().0.iter().zip(out.as_chunks_mut::<N>().0) {
            let alpha = px[N - 1].clamp(0.0, 1.0);
            // No colour is left where the pixel is clear.
            let mut by = [if alpha > 0.0 { alpha } else { f32::INFINITY }; N];
            let mut px = *px;
            (px[N - 1], by[N - 1]) = (alpha, 1.0);
            for c in 0..N {
                out[c] = sample(px[c] / by[c]);
            }
        }
    } else {
        for (sum, out) in sums.iter().zip(out) {
            *out = sample(*sum);
        }
    }
}

const fn has_alpha(channels: usize) -> bool {
    channels == 2 || channels == 4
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
    /// Whether the last of every `N` samples is `full`; whole blocks of them at a time.
    fn all<S: Copy + PartialEq, const N: usize>(samples: &[S], full: S) -> bool {
        samples.as_chunks::<N>().0.chunks(256).all(|block| block.iter().fold(true, |all, px| all & (px[N - 1] == full)))
    }
    match img {
        DynamicImage::ImageRgba8(buf) => all::<_, 4>(buf, 255),
        DynamicImage::ImageLumaA8(buf) => all::<_, 2>(buf, 255),
        DynamicImage::ImageRgba16(buf) => all::<_, 4>(buf, u16::MAX),
        DynamicImage::ImageLumaA16(buf) => all::<_, 2>(buf, u16::MAX),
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
                    let key = (typst::utils::hash128(raster), target.0, target.1, jpeg_quality);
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
                    let key = (typst::utils::hash128(raster), target.0, target.1, jpeg_quality);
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
    let key: CacheKey = (typst::utils::hash128(raster), target.0, target.1, jpeg_quality);
    let icc = raster.icc().cloned().map(Smart::Custom).unwrap_or(Smart::Auto);
    let cache = CACHE.get_or_init(Default::default);
    if let Some((_, data, format)) = cache.lock().ok()?.iter().find(|(k, _, _)| *k == key).cloned() {
        return RasterImage::new(data, format, icc).ok();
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
        resize(dyn_img, real_alpha, target)?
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
    let next = if want_jpg {
        let encoded = crate::jpeg::encode_image(&out_img, jpeg_quality.unwrap_or(90)).ok()?;
        if !needs_resize && encoded.len() >= raw.len() {
            return None;
        }
        RasterImage::new(Bytes::new(encoded), ExchangeFormat::Jpg, icc).ok()?
    } else {
        for_pdf(out_img, icc, BARE)?
    };
    if let Ok(mut c) = cache.lock() {
        c.push((key, next.data().clone(), next.format()));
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

    /// Made-up samples that are the same every time, with stretches of one value.
    fn picture(width: u32, height: u32, channels: usize) -> Vec<u16> {
        let (mut state, mut flat) = (0x2545_f491_4f6c_dd1du64 ^ width as u64, 0);
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u32
        };
        (0..(width * height) as usize * channels)
            .map(|_| {
                let n = next();
                if n.is_multiple_of(97) {
                    flat = [0, 0xffff, 0x8000, 0x1234][n as usize / 97 % 4];
                }
                if n % 7 < 4 { flat } else { n as u16 }
            })
            .collect()
    }

    /// What `resample` is to give, worked out one value after another; `max` is the largest sample.
    fn plainly(samples: &[u16], max: f32, src: &Pixels, window: [f64; 4], size: (u32, u32)) -> Vec<u16> {
        let n = src.channels;
        let (width, height) = (src.width as usize, src.height as usize);
        let across = Weights::new(width, window[0], window[2], size.0 as usize);
        let down = Weights::new(height, window[1], window[3], size.1 as usize);
        let value = |x: usize, y: usize, c: usize| {
            let px = &samples[(y * width + x) * n..][..n];
            let alpha = if src.has_alpha() { px[n - 1] as f32 / max } else { 1.0 };
            if src.has_alpha() && c == n - 1 { alpha } else { px[c] as f32 / max * alpha }
        };
        let (x0, y0) = (across.span().0, down.span().0);
        let mut out = Vec::new();
        for oy in 0..size.1 as usize {
            for ox in 0..size.0 as usize {
                let px: Vec<f32> = (0..n)
                    .map(|c| {
                        let (top, rows) = down.taps(oy);
                        rows.iter().enumerate().fold(0.0, |sum, (y, weight)| {
                            let (left, columns) = across.taps(ox);
                            let row = columns.iter().enumerate().fold(0.0, |sum, (x, weight)| {
                                sum + value(x0 + left + x, y0 + top + y, c) * weight
                            });
                            sum + row * weight
                        })
                    })
                    .collect();
                let alpha = if src.has_alpha() { px[n - 1].clamp(0.0, 1.0) } else { 1.0 };
                for (c, sum) in px.iter().enumerate() {
                    let value = match src.has_alpha() {
                        true if c == n - 1 => alpha,
                        true if alpha > 0.0 => sum / alpha,
                        true => 0.0,
                        false => *sum,
                    };
                    out.push((value.clamp(0.0, 1.0) * max + 0.5) as u16);
                }
            }
        }
        out
    }

    #[test]
    fn whole_rows_at_once_come_out_as_one_value_after_another() {
        let sizes = [
            ((1, 1), (3, 2)),
            ((7, 5), (3, 2)),
            ((33, 40), (32, 40)),
            ((64, 48), (17, 13)),
            ((97, 61), (13, 9)),
            ((31, 300), (12, 141)),
            ((300, 7), (40, 1)),
        ];
        for ((width, height), size) in sizes {
            let (w, h) = (width as f64, height as f64);
            for window in [[0.0, 0.0, w, h], [0.2 * w, 0.1 * h, 0.9 * w, 0.75 * h]] {
                for channels in 1..=4 {
                    let samples = picture(width, height, channels);
                    let of = |samples| Pixels { width, height, channels, samples };
                    let src = of(SampleBuf::Sixteen(samples.clone()));
                    let SampleBuf::Sixteen(out) = resample(&src, window, size).samples else { panic!() };
                    assert_eq!(out, plainly(&samples, 65535.0, &src, window, size), "{channels} × 16 bits, {width}x{height} to {size:?}");
                    let samples: Vec<u16> = samples.into_iter().map(|s| s >> 8).collect();
                    let src = of(SampleBuf::Eight(samples.iter().map(|&s| s as u8).collect()));
                    let SampleBuf::Eight(out) = resample(&src, window, size).samples else { panic!() };
                    let out: Vec<u16> = out.into_iter().map(u16::from).collect();
                    assert_eq!(out, plainly(&samples, 255.0, &src, window, size), "{channels} × 8 bits, {width}x{height} to {size:?}");
                }
            }
        }
    }

    #[test]
    fn a_picture_is_resized_in_the_channels_it_needs() {
        let (w, h, size) = (30, 20, (11, 7));
        let window = [0.0, 0.0, w as f64, h as f64];
        let raw = |channels| picture(w, h, channels);
        let kinds: [DynamicImage; 8] = [
            image::GrayImage::from_raw(w, h, raw(1).iter().map(|&s| s as u8).collect()).unwrap().into(),
            image::GrayAlphaImage::from_raw(w, h, raw(2).iter().map(|&s| s as u8).collect()).unwrap().into(),
            image::RgbImage::from_raw(w, h, raw(3).iter().map(|&s| s as u8).collect()).unwrap().into(),
            image::RgbaImage::from_raw(w, h, raw(4).iter().map(|&s| s as u8).collect()).unwrap().into(),
            DynamicImage::ImageLuma16(image::ImageBuffer::from_raw(w, h, raw(1)).unwrap()),
            DynamicImage::ImageLumaA16(image::ImageBuffer::from_raw(w, h, raw(2)).unwrap()),
            DynamicImage::ImageRgb16(image::ImageBuffer::from_raw(w, h, raw(3)).unwrap()),
            DynamicImage::ImageRgba16(image::ImageBuffer::from_raw(w, h, raw(4)).unwrap()),
        ];
        for img in kinds {
            for alpha in [false, true] {
                if alpha && !img.color().has_alpha() {
                    continue;
                }
                let (channels, samples) = match (img.color().has_color(), alpha) {
                    (false, false) => (1, img.to_luma8().into_raw()),
                    (false, true) => (2, img.to_luma_alpha8().into_raw()),
                    (true, false) => (3, img.to_rgb8().into_raw()),
                    (true, true) => (4, img.to_rgba8().into_raw()),
                };
                let src = Pixels { width: w, height: h, channels, samples: SampleBuf::Eight(samples) };
                let SampleBuf::Eight(expected) = resample(&src, window, size).samples else { panic!() };
                let out = resize(&img, alpha, size).unwrap();
                assert_eq!((out.width(), out.height()), size);
                assert_eq!(out.color().channel_count() as usize, channels, "{:?}", img.color());
                assert!(out.as_bytes() == expected, "{:?}", img.color());
            }
        }
    }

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
