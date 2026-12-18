//! Lazy raster image proxying and on-demand materialization.
//!
//! During Typst layout, raster images only contribute their `(width, height, dpi)`
//! geometry. Substituting a tiny dimension-exact SVG placeholder avoids eagerly
//! decoding hundreds of full-resolution PNG/JPEG images (and pinning gigabytes of
//! raw RGBA pixel buffers in `PagedDocument` + `comemo`).
//!
//! When rendering an individual page (`png`/`rgba`/`jpeg`/`svg`/`rgb`), only the
//! images placed on *that* page are materialized (through a bounded LRU cache).
//! When exporting PDF, all unique images are decoded, filtered, downsampled to
//! `max_ppi`, and optionally JPEG-encoded in a single pass (parallelized on native).

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

use image::DynamicImage;
use matenadar_model::element::Filter;
#[cfg(not(target_arch = "wasm32"))]
use rayon::prelude::*;
use typst::foundations::{Bytes, Smart};
use typst::layout::{Frame, FrameItem};
use typst::model::Document as _;
use typst::visualize::{ExchangeFormat, Image, ImageKind, RasterImage};
use typst_layout::{Page, PagedDocument};

use crate::resample::{Pixels, SampleBuf, is_effectively_opaque, resample};
use crate::world::Files;

/// Specification of a raster image deferred until page render or PDF export.
#[derive(Clone, Debug)]
pub struct LazyImageSpec {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub dpi: Option<f64>,
    pub filter: Option<Filter>,
    pub opacity: f64,
    pub mask: Option<crate::tone::ResolvedImageMask>,
    pub version: u128,
}

/// Builds a tiny SVG placeholder whose natural Typst size (`width`/`height` at
/// `USVG_DEFAULT_DPI = 96`) matches the raster image's natural size at `spec.dpi`
/// (`DEFAULT_DPI = 72`) to sub-point precision.
pub fn placeholder_svg(spec: &LazyImageSpec, spec_id: u128) -> Vec<u8> {
    let dpi = spec.dpi.unwrap_or(72.0);
    let w_pt = spec.width as f64 * 72.0 / dpi;
    let h_pt = spec.height as f64 * 72.0 / dpi;
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w_pt:.4}pt" height="{h_pt:.4}pt" viewBox="0 0 {w} {h}"><desc>mt-lz:{spec_id:032x}</desc></svg>"#,
        w = spec.width,
        h = spec.height,
    )
    .into_bytes()
}

/// Builds a tiny SVG placeholder whose natural size matches a soft drop shadow's
/// padded bounding box (`(w + 2*spread) + 2*pad` by `(h + 2*spread) + 2*pad`).
pub fn shadow_placeholder_svg(spec: &crate::blur::ShadowSpec, spec_id: u128) -> Vec<u8> {
    let total_w = (spec.w_pt + 2.0 * spec.spread_pt).max(0.5) + 2.0 * spec.pad_pt;
    let total_h = (spec.h_pt + 2.0 * spec.spread_pt).max(0.5) + 2.0 * spec.pad_pt;
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{total_w:.4}pt" height="{total_h:.4}pt" viewBox="0 0 {total_w:.4} {total_h:.4}"><desc>mt-sh:{spec_id:032x}</desc></svg>"#,
    )
    .into_bytes()
}

/// Returns the placeholder's `LazyImageSpec` if `image` is a lazy proxy.
pub fn lookup<'a>(image: &Image, specs: &'a HashMap<u128, LazyImageSpec>) -> Option<&'a LazyImageSpec> {
    if specs.is_empty() {
        return None;
    }
    if let ImageKind::Svg(svg) = image.kind() {
        let key = typst::utils::hash128(svg.data().as_slice());
        return specs.get(&key);
    }
    None
}

/// Returns the placeholder's `ShadowSpec` if `image` is a lazy soft-shadow proxy.
pub fn lookup_shadow<'a>(
    image: &Image,
    shadows: &'a HashMap<u128, crate::blur::ShadowSpec>,
) -> Option<&'a crate::blur::ShadowSpec> {
    if shadows.is_empty() {
        return None;
    }
    if let ImageKind::Svg(svg) = image.kind() {
        let key = typst::utils::hash128(svg.data().as_slice());
        return shadows.get(&key);
    }
    None
}

/// Bounded LRU cache of materialized `RasterImage`s for interactive page renders.
/// Budget counts estimated decoded RGBA pixels + compressed bytes so 32-bit WASM
/// never accumulates gigabytes of bitmaps across scrolled pages.
#[cfg(target_arch = "wasm32")]
const RASTER_CACHE_BYTES: usize = 64 << 20;
#[cfg(not(target_arch = "wasm32"))]
const RASTER_CACHE_BYTES: usize = 256 << 20;

type RasterCacheKey = (u128, u128);
struct RasterCacheEntry {
    key: RasterCacheKey,
    raster: RasterImage,
    approx_bytes: usize,
}

static RASTER_CACHE: OnceLock<Mutex<Vec<RasterCacheEntry>>> = OnceLock::new();

/// Clears cached materialized rasters (called by `evict_cache`).
pub fn clear_caches() {
    if let Some(cache) = RASTER_CACHE.get()
        && let Ok(mut guard) = cache.lock()
    {
        guard.clear();
        guard.shrink_to_fit();
    }
}

fn approx_raster_bytes(r: &RasterImage) -> usize {
    let pixels = (r.width() as usize).saturating_mul(r.height() as usize).saturating_mul(4);
    pixels.saturating_add(r.data().len())
}

const SHADOW_CACHE_TAG: u128 = 0x5348_4144_4f57u128;

fn cache_get(cache_key: RasterCacheKey) -> Option<RasterImage> {
    let cache = RASTER_CACHE.get_or_init(Default::default);
    if let Ok(mut guard) = cache.lock()
        && let Some(pos) = guard.iter().position(|e| e.key == cache_key)
    {
        let entry = guard.remove(pos);
        let raster = entry.raster.clone();
        guard.push(entry);
        return Some(raster);
    }
    None
}

fn cache_insert(cache_key: RasterCacheKey, raster: &RasterImage) {
    let approx_bytes = approx_raster_bytes(raster);
    if approx_bytes > RASTER_CACHE_BYTES {
        return;
    }
    let cache = RASTER_CACHE.get_or_init(Default::default);
    if let Ok(mut guard) = cache.lock()
        && !guard.iter().any(|e| e.key == cache_key)
    {
        guard.push(RasterCacheEntry { key: cache_key, raster: raster.clone(), approx_bytes });
        let mut total: usize = guard.iter().map(|e| e.approx_bytes).sum();
        while total > RASTER_CACHE_BYTES && guard.len() > 1 {
            total = total.saturating_sub(guard.remove(0).approx_bytes);
        }
    }
}

/// Decodes and (if needed) filters/fades/masks a single `LazyImageSpec` into a
/// `RasterImage`, returning `None` if the underlying asset bytes are not yet
/// present (e.g., registered only via `addFileMeta` while streaming in the browser).
pub fn materialize_spec(spec_key: u128, spec: &LazyImageSpec, files: &Files) -> Option<RasterImage> {
    let raw = files.read(&spec.path)?;
    let raw_hash = typst::utils::hash128(raw.as_slice());
    let mask_bytes: Option<Bytes> = spec
        .mask
        .as_ref()
        .and_then(|m| m.mask_src.as_deref())
        .and_then(|src| files.read(src));
    let content_hash = match &mask_bytes {
        Some(mb) => typst::utils::hash128(&(raw_hash, typst::utils::hash128(mb.as_slice()))),
        None => raw_hash,
    };
    let cache_key = (spec_key, content_hash);

    if let Some(raster) = cache_get(cache_key) {
        return Some(raster);
    }

    let raster = decode_spec_bytes(&raw, spec, mask_bytes.as_deref())?;
    cache_insert(cache_key, &raster);
    Some(raster)
}

/// Rasterizes a soft drop shadow `ShadowSpec` into a `RasterImage`, cached in
/// the same bounded LRU `RASTER_CACHE` as lazy raster images.
pub fn materialize_shadow(spec_key: u128, spec: &crate::blur::ShadowSpec) -> Option<RasterImage> {
    let cache_key = (spec_key, SHADOW_CACHE_TAG);
    if let Some(raster) = cache_get(cache_key) {
        return Some(raster);
    }

    let (_, _, png) = crate::blur::render_shadow_png(spec)?;
    let raster = RasterImage::new(Bytes::new(png), ExchangeFormat::Png, Smart::Auto).ok()?;
    cache_insert(cache_key, &raster);
    Some(raster)
}

fn decode_spec_bytes(
    raw: &Bytes,
    spec: &LazyImageSpec,
    mask_bytes: Option<&[u8]>,
) -> Option<RasterImage> {
    let has_filter = spec.filter.as_ref().is_some_and(|f| !f.is_identity());
    let has_opacity = spec.opacity < 1.0;
    let has_mask = spec.mask.as_ref().is_some_and(|m| !m.is_empty());
    if !has_filter && !has_opacity && !has_mask {
        let fmt = crate::glyphs::image_info(raw)
            .map(|i| i.format)
            .or_else(|| detect_exchange_format(raw))?;
        return RasterImage::new(raw.clone(), fmt, Smart::Auto).ok();
    }
    let (data, ext) = crate::tone::apply_with_mask(
        raw,
        spec.filter.as_ref(),
        spec.opacity,
        spec.mask.as_ref(),
        mask_bytes,
    )?;
    let fmt = if ext == "jpg" { ExchangeFormat::Jpg } else { ExchangeFormat::Png };
    RasterImage::new(Bytes::new(data), fmt, Smart::Auto).ok()
}

fn detect_exchange_format(raw: &[u8]) -> Option<ExchangeFormat> {
    match image::guess_format(raw).ok()? {
        image::ImageFormat::Png => Some(ExchangeFormat::Png),
        image::ImageFormat::Jpeg => Some(ExchangeFormat::Jpg),
        image::ImageFormat::Gif => Some(ExchangeFormat::Gif),
        image::ImageFormat::WebP => Some(ExchangeFormat::Webp),
        _ => None,
    }
}

fn frame_has_lazy(
    frame: &Frame,
    specs: &HashMap<u128, LazyImageSpec>,
    shadows: &HashMap<u128, crate::blur::ShadowSpec>,
) -> bool {
    if specs.is_empty() && shadows.is_empty() {
        return false;
    }
    for (_, item) in frame.items() {
        match item {
            FrameItem::Group(g) if frame_has_lazy(&g.frame, specs, shadows) => return true,
            FrameItem::Image(img, _, _)
                if lookup(img, specs).is_some() || lookup_shadow(img, shadows).is_some() =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// Returns a copy of `page` with all lazy image and soft-shadow placeholders
/// materialized to real `RasterImage`s. Pages without lazy placeholders are
/// returned cheaply with zero frame cloning.
pub fn materialize_page(
    page: &Page,
    specs: &HashMap<u128, LazyImageSpec>,
    shadows: &HashMap<u128, crate::blur::ShadowSpec>,
    files: &Files,
) -> Page {
    if !frame_has_lazy(&page.frame, specs, shadows) {
        return page.clone();
    }
    let mut out = page.clone();
    materialize_frame(&mut out.frame, specs, shadows, files);
    out
}

fn materialize_frame(
    frame: &mut Frame,
    specs: &HashMap<u128, LazyImageSpec>,
    shadows: &HashMap<u128, crate::blur::ShadowSpec>,
    files: &Files,
) {
    if !frame_has_lazy(frame, specs, shadows) {
        return;
    }
    frame.retain(|item| {
        match item {
            FrameItem::Group(g) => materialize_frame(&mut g.frame, specs, shadows, files),
            FrameItem::Image(img, _, _) => {
                if let ImageKind::Svg(svg) = img.kind() {
                    let key = typst::utils::hash128(svg.data().as_slice());
                    if let Some(spec) = specs.get(&key) {
                        if let Some(raster) = materialize_spec(key, spec, files) {
                            *img = Image::new(raster, img.alt().map(Into::into), img.scaling());
                        }
                    } else if let Some(shadow) = shadows.get(&key)
                        && let Some(raster) = materialize_shadow(key, shadow)
                    {
                        *img = Image::new(raster, img.alt().map(Into::into), img.scaling());
                    }
                }
            }
            _ => {}
        }
        true
    });
}

/// Computes the target `(w, h)` for a lazy image placed at `(draw_w_pt, draw_h_pt)` under
/// `max_ppi` and `jpeg_quality`, matching `resample::target_for_image`.
fn pdf_target_dims(
    orig_w: u32,
    orig_h: u32,
    draw_w_pt: f64,
    draw_h_pt: f64,
    max_ppi: Option<f64>,
) -> Option<(u32, u32)> {
    let ppi = max_ppi?;
    if orig_w == 0 || orig_h == 0 {
        return None;
    }
    let w_in = draw_w_pt / 72.0;
    let h_in = draw_h_pt / 72.0;
    if w_in > 0.0 && h_in > 0.0 {
        let tw = (w_in * ppi).ceil().max(1.0) as u32;
        let th = (h_in * ppi).ceil().max(1.0) as u32;
        if orig_w > tw || orig_h > th {
            return Some((tw.min(orig_w), th.min(orig_h)));
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PdfWorkKey {
    Image(u128, Option<(u32, u32)>),
    Shadow(u128),
}

enum PdfWorkItem {
    Image(LazyImageSpec),
    Shadow(crate::blur::ShadowSpec),
}

fn collect_pdf_work(
    frame: &Frame,
    specs: &HashMap<u128, LazyImageSpec>,
    shadows: &HashMap<u128, crate::blur::ShadowSpec>,
    max_ppi: Option<f64>,
    seen: &mut HashSet<PdfWorkKey>,
    work: &mut Vec<(PdfWorkKey, PdfWorkItem)>,
) {
    for (_, item) in frame.items() {
        match item {
            FrameItem::Group(g) => {
                collect_pdf_work(&g.frame, specs, shadows, max_ppi, seen, work);
            }
            FrameItem::Image(img, draw_size, _) => {
                if let ImageKind::Svg(svg) = img.kind() {
                    let key = typst::utils::hash128(svg.data().as_slice());
                    if let Some(spec) = specs.get(&key) {
                        let target = pdf_target_dims(
                            spec.width,
                            spec.height,
                            draw_size.x.to_pt(),
                            draw_size.y.to_pt(),
                            max_ppi,
                        );
                        let wk = PdfWorkKey::Image(key, target);
                        if seen.insert(wk) {
                            work.push((wk, PdfWorkItem::Image(spec.clone())));
                        }
                    } else if let Some(shadow) = shadows.get(&key) {
                        let wk = PdfWorkKey::Shadow(key);
                        if seen.insert(wk) {
                            work.push((wk, PdfWorkItem::Shadow(shadow.clone())));
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn build_pdf_raster(
    spec_key: u128,
    spec: &LazyImageSpec,
    target: Option<(u32, u32)>,
    jpeg_quality: Option<u8>,
    files: &Files,
) -> Option<RasterImage> {
    let raw = files.read(&spec.path)?;
    let has_filter = spec.filter.as_ref().is_some_and(|f| !f.is_identity());
    let has_opacity = spec.opacity < 1.0;
    let has_mask = spec.mask.as_ref().is_some_and(|m| !m.is_empty());
    let info = crate::glyphs::image_info(&raw);
    let orig_fmt = info.map(|i| i.format).or_else(|| detect_exchange_format(&raw))?;
    let was_jpg = matches!(orig_fmt, ExchangeFormat::Jpg);

    // Fast path: no filter, no opacity, no mask, no resize, and no JPEG re-encode needed.
    if !has_filter
        && !has_opacity
        && !has_mask
        && target.is_none()
        && (jpeg_quality.is_none() || was_jpg || spec.width < 64 || spec.height < 64)
    {
        return materialize_spec(spec_key, spec, files);
    }

    // Single decode -> optional filter/opacity/mask -> optional Lanczos-3 resample -> single encode.
    let mut dyn_img = image::load_from_memory(&raw).ok()?;
    let (w, h) = (dyn_img.width(), dyn_img.height());
    if w == 0 || h == 0 {
        return None;
    }
    if has_filter || has_opacity || has_mask {
        let mask_bytes: Option<Bytes> = spec
            .mask
            .as_ref()
            .and_then(|m| m.mask_src.as_deref())
            .and_then(|src| files.read(src));
        dyn_img = crate::tone::apply_image_full(
            &dyn_img,
            spec.filter.as_ref(),
            spec.opacity,
            spec.mask.as_ref(),
            mask_bytes.as_deref(),
        );
    }
    let is_gray = !dyn_img.color().has_color();
    let real_alpha = dyn_img.color().has_alpha() && !is_effectively_opaque(&dyn_img);
    let needs_resize = target.is_some_and(|(tw, th)| w > tw || h > th);

    let (out_img, out_w, out_h) = if let Some((tw, th)) = target.filter(|&(tw, th)| w > tw || h > th) {
        let src = match (is_gray, real_alpha) {
            (true, false) => Pixels { width: w, height: h, channels: 1, samples: SampleBuf::Eight(dyn_img.to_luma8().into_raw()) },
            (true, true) => Pixels { width: w, height: h, channels: 2, samples: SampleBuf::Eight(dyn_img.to_luma_alpha8().into_raw()) },
            (false, false) => Pixels { width: w, height: h, channels: 3, samples: SampleBuf::Eight(dyn_img.to_rgb8().into_raw()) },
            (false, true) => Pixels { width: w, height: h, channels: 4, samples: SampleBuf::Eight(dyn_img.to_rgba8().into_raw()) },
        };
        let resampled = resample(&src, [0.0, 0.0, w as f64, h as f64], (tw, th));
        let SampleBuf::Eight(buf) = resampled.samples else { return None };
        let img = match resampled.channels {
            1 => DynamicImage::ImageLuma8(image::GrayImage::from_raw(tw, th, buf)?),
            2 => DynamicImage::ImageLumaA8(image::GrayAlphaImage::from_raw(tw, th, buf)?),
            3 => DynamicImage::ImageRgb8(image::RgbImage::from_raw(tw, th, buf)?),
            _ => DynamicImage::ImageRgba8(image::RgbaImage::from_raw(tw, th, buf)?),
        };
        (img, tw, th)
    } else if !has_filter && !has_opacity && !has_mask && (jpeg_quality.is_none() || was_jpg || is_gray || real_alpha) {
        // Nothing to transform; embed original bytes as-is.
        return RasterImage::new(raw, orig_fmt, Smart::Auto).ok();
    } else {
        (dyn_img, w, h)
    };

    let want_jpg = !real_alpha
        && ((was_jpg && (needs_resize || has_filter))
            || (jpeg_quality.is_some() && !is_gray && out_w >= 64 && out_h >= 64));

    let (encoded, fmt) = if want_jpg {
        let q = jpeg_quality.unwrap_or(92);
        let mut buf = Vec::new();
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, q);
        let rgb = if matches!(out_img, DynamicImage::ImageRgb8(_) | DynamicImage::ImageLuma8(_)) {
            out_img
        } else {
            DynamicImage::ImageRgb8(out_img.to_rgb8())
        };
        rgb.write_with_encoder(enc).ok()?;
        if !needs_resize && !has_filter && !has_opacity && !has_mask && buf.len() >= raw.len() {
            return RasterImage::new(raw, orig_fmt, Smart::Auto).ok();
        }
        (buf, ExchangeFormat::Jpg)
    } else {
        let buf = crate::tone::encode_fast_png(&out_img)?;
        (buf, ExchangeFormat::Png)
    };
    RasterImage::new(Bytes::new(encoded), fmt, Smart::Auto).ok()
}

fn apply_pdf_frame(
    frame: &mut Frame,
    specs: &HashMap<u128, LazyImageSpec>,
    shadows: &HashMap<u128, crate::blur::ShadowSpec>,
    max_ppi: Option<f64>,
    replaced: &HashMap<PdfWorkKey, RasterImage>,
) -> bool {
    if !frame_has_lazy(frame, specs, shadows) {
        return false;
    }
    let mut changed = false;
    frame.retain(|item| {
        match item {
            FrameItem::Group(g) => {
                changed |= apply_pdf_frame(&mut g.frame, specs, shadows, max_ppi, replaced);
            }
            FrameItem::Image(img, draw_size, _) => {
                if let ImageKind::Svg(svg) = img.kind() {
                    let key = typst::utils::hash128(svg.data().as_slice());
                    if let Some(spec) = specs.get(&key) {
                        let target = pdf_target_dims(
                            spec.width,
                            spec.height,
                            draw_size.x.to_pt(),
                            draw_size.y.to_pt(),
                            max_ppi,
                        );
                        if let Some(raster) = replaced.get(&PdfWorkKey::Image(key, target)) {
                            *img = Image::new(raster.clone(), img.alt().map(Into::into), img.scaling());
                            changed = true;
                        }
                    } else if shadows.contains_key(&key)
                        && let Some(raster) = replaced.get(&PdfWorkKey::Shadow(key))
                    {
                        *img = Image::new(raster.clone(), img.alt().map(Into::into), img.scaling());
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

/// Materializes all lazy image and soft-shadow placeholders in `doc` for PDF
/// export in a single pass (applying filters, opacity, masks, `max_ppi`
/// downsampling for photos, and `jpeg_quality` together, parallelized via
/// `rayon` on native targets; shadows are never downsampled by `max_ppi`).
pub fn materialize_document_for_pdf(
    doc: PagedDocument,
    specs: &HashMap<u128, LazyImageSpec>,
    shadows: &HashMap<u128, crate::blur::ShadowSpec>,
    files: &Files,
    max_ppi: Option<f32>,
    jpeg_quality: Option<u8>,
) -> PagedDocument {
    if specs.is_empty() && shadows.is_empty() {
        return doc;
    }
    let valid_ppi = max_ppi.filter(|v| v.is_finite() && *v > 0.0).map(|v| v as f64);
    let quality = jpeg_quality.map(|q| q.clamp(1, 100));

    let mut seen: HashSet<PdfWorkKey> = HashSet::new();
    let mut work: Vec<(PdfWorkKey, PdfWorkItem)> = Vec::new();
    for page in doc.pages() {
        collect_pdf_work(&page.frame, specs, shadows, valid_ppi, &mut seen, &mut work);
    }
    if work.is_empty() {
        return doc;
    }

    let build_item = |(wk, item): (PdfWorkKey, PdfWorkItem)| match (wk, item) {
        (PdfWorkKey::Image(key, target), PdfWorkItem::Image(spec)) => {
            build_pdf_raster(key, &spec, target, quality, files).map(|r| (wk, r))
        }
        (PdfWorkKey::Shadow(key), PdfWorkItem::Shadow(shadow)) => {
            materialize_shadow(key, &shadow).map(|r| (wk, r))
        }
        _ => None,
    };

    #[cfg(not(target_arch = "wasm32"))]
    let built: Vec<(PdfWorkKey, RasterImage)> = work.into_par_iter().filter_map(build_item).collect();

    #[cfg(target_arch = "wasm32")]
    let built: Vec<(PdfWorkKey, RasterImage)> = work.into_iter().filter_map(build_item).collect();

    if built.is_empty() {
        return doc;
    }
    let replaced: HashMap<PdfWorkKey, RasterImage> = built.into_iter().collect();
    let mut pages = doc.pages().to_vec();
    let mut changed = false;
    for page in &mut pages {
        changed |= apply_pdf_frame(&mut page.frame, specs, shadows, valid_ppi, &replaced);
    }
    if !changed {
        return doc;
    }
    PagedDocument::new(pages.into_iter().collect(), doc.info().clone())
}
