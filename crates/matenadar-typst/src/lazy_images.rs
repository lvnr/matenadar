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
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use image::DynamicImage;
use matenadar_model::element::Filter;
#[cfg(not(target_arch = "wasm32"))]
use rayon::prelude::*;
use typst::foundations::{Bytes, Smart};
use typst::layout::{Frame, FrameItem, Size};
use typst::model::Document as _;
use typst::visualize::{ExchangeFormat, Image, ImageKind, ImageScaling, PixelEncoding, PixelFormat, RasterImage};
use typst_layout::{Page, PagedDocument};
use typst_render::RenderOptions;

use crate::embed::File;
use crate::resample::{is_effectively_opaque, resize};
use crate::world::Files;

/// Specification of a raster image deferred until page render or PDF export.
#[derive(Clone, Debug, PartialEq)]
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

impl LazyImageSpec {
    /// Whether the picture shows as its file has it.
    fn is_plain(&self) -> bool {
        let faded = self.opacity < 1.0;
        !faded && self.filter.as_ref().is_none_or(|f| f.is_identity()) && self.mask.as_ref().is_none_or(|m| m.is_empty())
    }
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

/// Bounded LRU cache of materialized pictures for interactive page renders.
/// Budget counts estimated decoded RGBA pixels + compressed bytes so 32-bit WASM
/// never accumulates gigabytes of bitmaps across scrolled pages. Pictures scaled
/// for the renderer (`SCALED`) count towards it, and originals make room for them.
#[cfg(target_arch = "wasm32")]
const RASTER_CACHE_BYTES: usize = 64 << 20;
#[cfg(not(target_arch = "wasm32"))]
const RASTER_CACHE_BYTES: usize = 256 << 20;

type RasterCacheKey = (u128, u128);
struct RasterCacheEntry {
    key: RasterCacheKey,
    picture: Picture,
    approx_bytes: usize,
}

/// A picture as its file, or its filter, fade and mask, leave it.
#[derive(Clone)]
enum Picture {
    /// For Typst to draw, which keeps it too until it next forgets what went unused.
    Raster(RasterImage),
    /// Its pixels, to scale from, which only the cache keeps.
    Pixels(Arc<DynamicImage>),
    /// Its file, for an SVG, which is known to hold a picture.
    File(File),
}

impl Picture {
    fn pixels(&self) -> Option<&DynamicImage> {
        match self {
            Picture::Raster(raster) => Some(raster.dynamic()),
            Picture::Pixels(pixels) => Some(pixels),
            Picture::File(_) => None,
        }
    }

    fn approx_bytes(&self) -> usize {
        match self {
            Picture::Raster(raster) => approx_raster_bytes(raster),
            Picture::Pixels(pixels) => pixels.as_bytes().len(),
            Picture::File((data, _)) => data.len(),
        }
    }
}

static RASTER_CACHE: OnceLock<Mutex<Vec<RasterCacheEntry>>> = OnceLock::new();

/// A picture at a size it was drawn at.
struct Scaled {
    raster: RasterImage,
    /// How many bytes it takes: a `RasterImage` holds its pixels twice.
    bytes: usize,
    /// What it takes beyond its original (see `extra`).
    extra: u64,
    /// How many times in a row `evict` has found it unused.
    unused: usize,
}

type ScaledKey = (RasterCacheKey, (u32, u32));

/// The pictures drawn of late at the sizes they were drawn at. Typst keeps them, and what
/// its renderer makes of them, for as long.
static SCALED: LazyLock<Mutex<HashMap<ScaledKey, Scaled>>> = LazyLock::new(Default::default);

/// Forgets the scaled pictures that went unused since the last `max_age` calls, as
/// `comemo::evict` does with what Typst made.
pub(crate) fn evict(max_age: usize) {
    if let Ok(mut scaled) = SCALED.lock() {
        scaled.retain(|_, s| {
            s.unused += 1;
            s.unused <= max_age
        });
    }
}

/// Forgets the pixels kept to scale pictures from: an export needs the room, and them not at all.
fn forget_pixels() {
    if let Some(cache) = RASTER_CACHE.get()
        && let Ok(mut guard) = cache.lock()
    {
        guard.retain(|e| !matches!(e.picture, Picture::Pixels(_)));
    }
}

/// Clears cached materialized rasters (called by `evict_cache`).
pub fn clear_caches() {
    if let Some(cache) = RASTER_CACHE.get()
        && let Ok(mut guard) = cache.lock()
    {
        guard.clear();
        guard.shrink_to_fit();
    }
    if let Ok(mut scaled) = SCALED.lock() {
        *scaled = HashMap::new();
    }
}

fn approx_raster_bytes(r: &RasterImage) -> usize {
    let pixels = (r.width() as usize).saturating_mul(r.height() as usize).saturating_mul(4);
    pixels.saturating_add(r.data().len())
}

const SHADOW_CACHE_TAG: u128 = 0x5348_4144_4f57u128;
/// Tells the key of a picture's file from that of the picture.
const FILE_CACHE_TAG: u128 = 0x4649_4c45u128;

fn cache_get(cache_key: RasterCacheKey) -> Option<Picture> {
    let cache = RASTER_CACHE.get_or_init(Default::default);
    if let Ok(mut guard) = cache.lock()
        && let Some(pos) = guard.iter().position(|e| e.key == cache_key)
    {
        let entry = guard.remove(pos);
        let picture = entry.picture.clone();
        guard.push(entry);
        return Some(picture);
    }
    None
}

/// Keeps a picture, in place of one there may be under its key.
fn cache_insert(cache_key: RasterCacheKey, picture: Picture) {
    let approx_bytes = picture.approx_bytes();
    if approx_bytes > RASTER_CACHE_BYTES {
        return;
    }
    let scaled: usize = SCALED.lock().map_or(0, |scaled| scaled.values().map(|s| s.bytes).sum());
    let limit = RASTER_CACHE_BYTES.saturating_sub(scaled);
    let cache = RASTER_CACHE.get_or_init(Default::default);
    if let Ok(mut guard) = cache.lock() {
        guard.retain(|e| e.key != cache_key);
        guard.push(RasterCacheEntry { key: cache_key, picture, approx_bytes });
        let mut total: usize = guard.iter().map(|e| e.approx_bytes).sum();
        while total > limit && guard.len() > 1 {
            total = total.saturating_sub(guard.remove(0).approx_bytes);
        }
    }
}

/// The cached raster under `cache_key`, or what `make` gives, cached.
fn cache_or(cache_key: RasterCacheKey, make: impl FnOnce() -> Option<RasterImage>) -> Option<RasterImage> {
    if let Some(Picture::Raster(raster)) = cache_get(cache_key) {
        return Some(raster);
    }
    let raster = make()?;
    cache_insert(cache_key, Picture::Raster(raster.clone()));
    Some(raster)
}

/// Where a picture is drawn: over how many points, under what transform.
#[derive(Clone, Copy)]
struct Drawn {
    size: Size,
    ts: tiny_skia::Transform,
}

/// The picture under `cache_key`, of `dims` pixels, scaled as Typst's renderer would scale it
/// to draw it; none where the renderer draws it as it is, or is to scale it itself. `original`
/// gives the picture if the cache has none.
fn scaled(
    dims: (u32, u32),
    cache_key: RasterCacheKey,
    drawn: Drawn,
    original: impl FnOnce() -> Option<Picture>,
) -> Option<RasterImage> {
    let size = (drawn.size.x.to_pt() as f32, drawn.size.y.to_pt() as f32);
    let to = crate::scale::fit(dims.0, dims.1, size, drawn.ts).filter(|to| *to != dims)?;
    let key = (cache_key, to);
    let extra = extra(dims, to);
    {
        let mut scaled = SCALED.lock().ok()?;
        if let Some(done) = scaled.get_mut(&key) {
            done.unused = 0;
            return Some(done.raster.clone());
        }
        let held: u64 = scaled.values().map(|s| s.extra).sum();
        if extra > 0 && held + extra > RASTER_CACHE_BYTES as u64 {
            return None;
        }
    }
    let picture = match cache_get(cache_key) {
        Some(picture) => picture,
        None => {
            let picture = original()?;
            cache_insert(cache_key, picture.clone());
            picture
        }
    };
    let pixels = picture.pixels()?;
    if (pixels.width(), pixels.height()) != dims {
        return None;
    }
    let raster = from_pixels(crate::scale::scale(pixels, to.0, to.1)?, Smart::Auto)?;
    if let Ok(mut scaled) = SCALED.lock() {
        scaled.insert(key, Scaled { raster: raster.clone(), bytes: 2 * raster.data().len(), extra, unused: 0 });
    }
    Some(raster)
}

/// How many bytes a picture of `dims` pixels takes at `to` pixels beyond what it takes as it
/// is, which Typst would keep instead: a `RasterImage` holds scaled pixels twice.
fn extra(dims: (u32, u32), to: (u32, u32)) -> u64 {
    let bytes = |(w, h): (u32, u32)| (w as u64 * h as u64).saturating_mul(4);
    bytes(to).saturating_mul(2).saturating_sub(bytes(dims))
}

/// Whether pictures may go into a PDF as bare pixels. It is all the PDF takes of them, but
/// Typst holds them twice: where memory is scarce they go as PNGs, which take longer.
pub(crate) const BARE: bool = !cfg!(target_arch = "wasm32");
/// How many bytes of bare pixels are held for one PDF at most.
const BARE_BYTES: u64 = 1 << 30;

/// Pixels as a picture for a PDF. All those of one PDF are to go in the same form, `bare` or
/// not, or it holds one that is used twice as two.
pub(crate) fn for_pdf(img: DynamicImage, icc: Smart<Bytes>, bare: bool) -> Option<RasterImage> {
    if bare {
        return from_pixels(img, icc);
    }
    RasterImage::new(Bytes::new(crate::tone::encode_fast_png(&img)?), ExchangeFormat::Png, icc).ok()
}

/// Pixels as a picture: the one a PNG file of them would give back, without the detour.
pub(crate) fn from_pixels(img: DynamicImage, icc: Smart<Bytes>) -> Option<RasterImage> {
    let encoding = match &img {
        DynamicImage::ImageLuma8(_) => PixelEncoding::Luma8,
        DynamicImage::ImageLumaA8(_) => PixelEncoding::Lumaa8,
        DynamicImage::ImageRgb8(_) => PixelEncoding::Rgb8,
        DynamicImage::ImageRgba8(_) => PixelEncoding::Rgba8,
        // The only way for Typst to take more bits a channel is a file.
        _ => return RasterImage::new(Bytes::new(crate::tone::encode_fast_png(&img)?), ExchangeFormat::Png, icc).ok(),
    };
    let format = PixelFormat { encoding, width: img.width(), height: img.height() };
    RasterImage::new(Bytes::new(img.into_bytes()), format, icc).ok()
}

/// Decodes and (if needed) filters/fades/masks a single `LazyImageSpec` into a
/// `RasterImage`, returning `None` if the underlying asset bytes are not yet
/// present (e.g., registered only via `addFileMeta` while streaming in the browser).
pub fn materialize_spec(spec_key: u128, spec: &LazyImageSpec, files: &Files) -> Option<RasterImage> {
    materialize_spec_at(spec_key, spec, files, None)
}

/// `materialize_spec`, at the size it is drawn at where that is known.
fn materialize_spec_at(spec_key: u128, spec: &LazyImageSpec, files: &Files, drawn: Option<Drawn>) -> Option<RasterImage> {
    let raw = files.read(&spec.path)?;
    let mask_bytes: Option<Bytes> = spec
        .mask
        .as_ref()
        .and_then(|m| m.mask_src.as_deref())
        .and_then(|src| files.read(src));
    // The files' own hashes, which they keep once taken.
    let cache_key = (spec_key, typst::utils::hash128(&(&raw, &mask_bytes)));
    drawn
        .and_then(|drawn| {
            scaled((spec.width, spec.height), cache_key, drawn, || original(&raw, spec, mask_bytes.as_deref()))
        })
        .or_else(|| cache_or(cache_key, || decode_spec_bytes(&raw, spec, mask_bytes.as_deref())))
}

/// Rasterizes a soft drop shadow `ShadowSpec` into a `RasterImage`, cached in
/// the same bounded LRU `RASTER_CACHE` as lazy raster images.
pub fn materialize_shadow(spec_key: u128, spec: &crate::blur::ShadowSpec) -> Option<RasterImage> {
    cache_or((spec_key, SHADOW_CACHE_TAG), || {
        let (_, _, png) = crate::blur::render_shadow_png(spec)?;
        RasterImage::new(Bytes::new(png), ExchangeFormat::Png, Smart::Auto).ok()
    })
}

/// `materialize_shadow`, at the size it is drawn at where that is known.
fn materialize_shadow_at(spec_key: u128, spec: &crate::blur::ShadowSpec, drawn: Option<Drawn>) -> Option<RasterImage> {
    let original = || Some(Picture::Pixels(Arc::new(crate::blur::render_shadow(spec)?.into())));
    drawn
        .and_then(|drawn| scaled(crate::blur::shadow_size(spec)?, (spec_key, SHADOW_CACHE_TAG), drawn, original))
        .or_else(|| materialize_shadow(spec_key, spec))
}

/// `materialize_shadow` for a PDF (see `for_pdf`).
fn shadow_for_pdf(spec_key: u128, spec: &crate::blur::ShadowSpec, bare: bool) -> Option<RasterImage> {
    if !bare {
        return materialize_shadow(spec_key, spec);
    }
    let pixels = match cache_get((spec_key, SHADOW_CACHE_TAG)).as_ref().and_then(Picture::pixels) {
        Some(pixels) => pixels.clone(),
        None => crate::blur::render_shadow(spec)?.into(),
    };
    from_pixels(pixels, Smart::Auto)
}

/// The file of the picture or shadow a placeholder with the hash `key` stands for, as
/// `materialize_page` would have Typst write it into an SVG; none where it leaves the
/// placeholder in place.
pub(crate) fn file_of(
    key: u128,
    specs: &HashMap<u128, LazyImageSpec>,
    shadows: &HashMap<u128, crate::blur::ShadowSpec>,
    files: &Files,
) -> Option<File> {
    if let Some(spec) = specs.get(&key) {
        let raw = files.read(&spec.path)?;
        let mask = spec.mask.as_ref().and_then(|m| m.mask_src.as_deref()).and_then(|src| files.read(src));
        cached_file((key, typst::utils::hash128(&(&raw, &mask))), || {
            if spec.is_plain() {
                let format = exchange_format(&raw)?;
                return Some((raw, format));
            }
            toned_file(&raw, spec, mask.as_deref())
        })
    } else {
        let shadow = shadows.get(&key)?;
        cached_file((key, SHADOW_CACHE_TAG), || Some((Bytes::new(crate::blur::render_shadow_png(shadow)?.2), ExchangeFormat::Png)))
    }
}

/// The file kept for the picture under `cache_key`, or the one `make` gives, if Typst can decode it.
fn cached_file(cache_key: RasterCacheKey, make: impl FnOnce() -> Option<File>) -> Option<File> {
    let cache_key = (cache_key.0 ^ FILE_CACHE_TAG, cache_key.1);
    if let Some(Picture::File(file)) = cache_get(cache_key) {
        return Some(file);
    }
    let file = make()?;
    if !crate::embed::is_sound(&file) {
        RasterImage::new(file.0.clone(), file.1, Smart::Auto).ok()?;
    }
    cache_insert(cache_key, Picture::File(file.clone()));
    Some(file)
}

fn decode_spec_bytes(
    raw: &Bytes,
    spec: &LazyImageSpec,
    mask_bytes: Option<&[u8]>,
) -> Option<RasterImage> {
    if spec.is_plain() {
        return RasterImage::new(raw.clone(), exchange_format(raw)?, Smart::Auto).ok();
    }
    let (data, format) = toned_file(raw, spec, mask_bytes)?;
    RasterImage::new(data, format, Smart::Auto).ok()
}

/// A picture filtered, faded and masked, as a file.
fn toned_file(raw: &Bytes, spec: &LazyImageSpec, mask_bytes: Option<&[u8]>) -> Option<File> {
    let (data, ext) = crate::tone::apply_with_mask(
        raw,
        spec.filter.as_ref(),
        spec.opacity,
        spec.mask.as_ref(),
        mask_bytes,
    )?;
    Some((Bytes::new(data), if ext == "jpg" { ExchangeFormat::Jpg } else { ExchangeFormat::Png }))
}

/// What `decode_spec_bytes` gives, to scale from: its pixels alone, where Typst needn't decode them.
fn original(raw: &Bytes, spec: &LazyImageSpec, mask_bytes: Option<&[u8]>) -> Option<Picture> {
    let img = if !spec.is_plain() {
        let (img, jpeg) = crate::tone::toned(raw, spec.filter.as_ref(), spec.opacity, spec.mask.as_ref(), mask_bytes)?;
        // A PNG would give back the pixels it is given; a JPEG doesn't.
        if jpeg { image::load_from_memory(&crate::jpeg::encode_image(&img, 92).ok()?).ok()? } else { img }
    } else if is_turned(raw) {
        return decode_spec_bytes(raw, spec, mask_bytes).map(Picture::Raster);
    } else {
        image::load_from_memory(raw).ok()?
    };
    Some(Picture::Pixels(Arc::new(img)))
}

/// Whether a file says that its picture is to be turned or mirrored, as Typst does with it.
fn is_turned(raw: &Bytes) -> bool {
    let exif = exif::Reader::new().read_from_container(&mut std::io::Cursor::new(raw)).ok();
    exif.as_ref()
        .and_then(|exif| exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)?.value.get_uint(0))
        .is_some_and(|orientation| (2..=8).contains(&orientation))
}

fn exchange_format(raw: &[u8]) -> Option<ExchangeFormat> {
    crate::glyphs::image_info(raw).map(|i| i.format).or_else(|| detect_exchange_format(raw))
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
    materialize(page, specs, shadows, files, None)
}

/// `materialize_page` for Typst's renderer, which is to draw the page under `opts`:
/// the images at the size it draws them at, as it would scale them itself.
pub(crate) fn materialize_page_for(
    page: &Page,
    specs: &HashMap<u128, LazyImageSpec>,
    shadows: &HashMap<u128, crate::blur::ShadowSpec>,
    files: &Files,
    opts: &RenderOptions,
) -> Page {
    let scale = opts.pixel_per_pt.get() as f32;
    materialize(page, specs, shadows, files, Some(tiny_skia::Transform::from_scale(scale, scale)))
}

fn materialize(
    page: &Page,
    specs: &HashMap<u128, LazyImageSpec>,
    shadows: &HashMap<u128, crate::blur::ShadowSpec>,
    files: &Files,
    ts: Option<tiny_skia::Transform>,
) -> Page {
    let mut out = page.clone();
    if frame_has_lazy(&page.frame, specs, shadows) {
        materialize_frame(&mut out.frame, specs, shadows, files, ts);
    }
    out
}

/// `ts` is what the frame is drawn under, where known, but for where it stands, which
/// has no part in the size of a picture.
fn materialize_frame(
    frame: &mut Frame,
    specs: &HashMap<u128, LazyImageSpec>,
    shadows: &HashMap<u128, crate::blur::ShadowSpec>,
    files: &Files,
    ts: Option<tiny_skia::Transform>,
) {
    if !frame_has_lazy(frame, specs, shadows) {
        return;
    }
    frame.retain(|item| {
        match item {
            FrameItem::Group(g) => {
                let t = g.transform;
                let own = tiny_skia::Transform::from_row(t.sx.get() as f32, t.ky.get() as f32, t.kx.get() as f32, t.sy.get() as f32, 0.0, 0.0);
                materialize_frame(&mut g.frame, specs, shadows, files, ts.map(|ts| ts.pre_concat(own)));
            }
            FrameItem::Image(img, size, _) => {
                if let ImageKind::Svg(svg) = img.kind() {
                    let key = typst::utils::hash128(svg.data().as_slice());
                    let smooth = img.scaling() != Smart::Custom(ImageScaling::Pixelated);
                    let drawn = ts.filter(|_| smooth).map(|ts| Drawn { size: *size, ts });
                    if let Some(spec) = specs.get(&key) {
                        if let Some(raster) = materialize_spec_at(key, spec, files, drawn) {
                            *img = Image::new(raster, img.alt().map(Into::into), img.scaling());
                        }
                    } else if let Some(shadow) = shadows.get(&key)
                        && let Some(raster) = materialize_shadow_at(key, shadow, drawn)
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

/// How many bytes the pixels made for a piece of work take, at most.
fn pixel_bytes(key: &PdfWorkKey, item: &PdfWorkItem) -> u64 {
    let (w, h) = match (key, item) {
        (PdfWorkKey::Image(_, Some(target)), _) => *target,
        (_, PdfWorkItem::Image(spec)) if spec.is_plain() => (0, 0),
        (_, PdfWorkItem::Image(spec)) => (spec.width, spec.height),
        (_, PdfWorkItem::Shadow(shadow)) => crate::blur::shadow_size(shadow).unwrap_or_default(),
    };
    4 * w as u64 * h as u64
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
    bare: bool,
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
        (resize(&dyn_img, real_alpha, (tw, th))?, tw, th)
    } else if !has_filter && !has_opacity && !has_mask && (jpeg_quality.is_none() || was_jpg || is_gray || real_alpha) {
        // Nothing to transform; embed original bytes as-is.
        return RasterImage::new(raw, orig_fmt, Smart::Auto).ok();
    } else {
        (dyn_img, w, h)
    };

    let want_jpg = !real_alpha
        && ((was_jpg && (needs_resize || has_filter))
            || (jpeg_quality.is_some() && !is_gray && out_w >= 64 && out_h >= 64));

    if !want_jpg {
        return for_pdf(out_img, Smart::Auto, bare);
    }
    let rgb = if matches!(out_img, DynamicImage::ImageRgb8(_) | DynamicImage::ImageLuma8(_)) {
        out_img
    } else {
        DynamicImage::ImageRgb8(out_img.to_rgb8())
    };
    let buf = crate::jpeg::encode_image(&rgb, jpeg_quality.unwrap_or(92)).ok()?;
    if !needs_resize && !has_filter && !has_opacity && !has_mask && buf.len() >= raw.len() {
        return RasterImage::new(raw, orig_fmt, Smart::Auto).ok();
    }
    RasterImage::new(Bytes::new(buf), ExchangeFormat::Jpg, Smart::Auto).ok()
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
    let limit = if BARE { BARE_BYTES } else { 0 };
    materialize_for_pdf(doc, (specs, shadows), files, max_ppi, jpeg_quality, limit)
}

/// `materialize_document_for_pdf`, with at most `limit` bytes of bare pixels.
pub(crate) fn materialize_for_pdf(
    doc: PagedDocument,
    (specs, shadows): (&HashMap<u128, LazyImageSpec>, &HashMap<u128, crate::blur::ShadowSpec>),
    files: &Files,
    max_ppi: Option<f32>,
    jpeg_quality: Option<u8>,
    limit: u64,
) -> PagedDocument {
    if specs.is_empty() && shadows.is_empty() {
        return doc;
    }
    if cfg!(target_arch = "wasm32") {
        forget_pixels();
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
    let bare = work.iter().map(|(key, item)| pixel_bytes(key, item)).sum::<u64>() <= limit;

    let build_item = |(wk, item): (PdfWorkKey, PdfWorkItem)| match (wk, item) {
        (PdfWorkKey::Image(key, target), PdfWorkItem::Image(spec)) => {
            build_pdf_raster(key, &spec, target, quality, files, bare).map(|r| (wk, r))
        }
        (PdfWorkKey::Shadow(key), PdfWorkItem::Shadow(shadow)) => {
            shadow_for_pdf(key, &shadow, bare).map(|r| (wk, r))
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

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GrayAlphaImage, GrayImage, ImageBuffer, ImageFormat, RgbImage, RgbaImage};

    fn encoded(img: &DynamicImage, format: ImageFormat) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    /// A PNG or JPEG file with EXIF data put in that says how to turn the picture.
    fn turned(file: &[u8], orientation: u8) -> Vec<u8> {
        let mut exif = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
        exif.extend([orientation, 0, 0, 0, 0, 0, 0, 0]);
        if file.starts_with(&[0xff, 0xd8]) {
            let len = (2 + 6 + exif.len()) as u16;
            [&file[..2], &[0xff, 0xe1], &len.to_be_bytes(), b"Exif\0\0", &exif, &file[2..]].concat()
        } else {
            let body = [b"eXIf".as_slice(), &exif].concat();
            let check = zlib_rs::crc32::crc32(0, &body);
            // The header is the first 33 bytes of a PNG; the data goes last, as some programs put it.
            let end = file.len() - 12;
            [&file[..end], &(exif.len() as u32).to_be_bytes(), &body, &check.to_be_bytes(), &file[end..]].concat()
        }
    }

    #[test]
    fn a_picture_is_scaled_from_what_typst_would_scale() {
        let at = |x: u32, y: u32, n: u32| (x * 37 + y * 11 + n * 71) as u8;
        let (w, h) = (23, 14);
        let gray = GrayImage::from_fn(w, h, |x, y| image::Luma([at(x, y, 0)]));
        let faded = GrayAlphaImage::from_fn(w, h, |x, y| image::LumaA([at(x, y, 0), at(x, y, 1)]));
        let rgb = RgbImage::from_fn(w, h, |x, y| image::Rgb([0, 1, 2].map(|n| at(x, y, n))));
        let rgba = RgbaImage::from_fn(w, h, |x, y| image::Rgba([0, 1, 2, 3].map(|n| at(x, y, n))));
        let deep: ImageBuffer<image::Rgb<u16>, Vec<u16>> = ImageBuffer::from_fn(w, h, |x, y| image::Rgb([0, 1, 2].map(|n| at(x, y, n) as u16 * 199)));
        let files = [
            encoded(&gray.clone().into(), ImageFormat::Png),
            encoded(&faded.into(), ImageFormat::Png),
            encoded(&rgb.clone().into(), ImageFormat::Png),
            encoded(&rgba.clone().into(), ImageFormat::Png),
            encoded(&DynamicImage::ImageRgb16(deep), ImageFormat::Png),
            encoded(&gray.into(), ImageFormat::Jpeg),
            encoded(&rgb.into(), ImageFormat::Jpeg),
            encoded(&rgba.into(), ImageFormat::WebP),
        ];
        let plain = LazyImageSpec { path: String::new(), width: w, height: h, dpi: None, filter: None, opacity: 1.0, mask: None, version: 0 };
        let feather = crate::tone::ResolvedImageMask { feather_x: 0.2, feather_y: 0.1, ..Default::default() };
        let toned = [
            LazyImageSpec { filter: Some(Filter { gray: true, contrast: Some(3.0), ..Default::default() }), ..plain.clone() },
            LazyImageSpec { filter: Some(Filter { gamma: Some(1.4), ..Default::default() }), ..plain.clone() },
            LazyImageSpec { opacity: 0.6, ..plain.clone() },
            LazyImageSpec { mask: Some(feather), ..plain.clone() },
        ];
        let same = |file: &Bytes, spec: &LazyImageSpec| {
            let (ours, theirs) = (original(file, spec, None).unwrap(), decode_spec_bytes(file, spec, None).unwrap());
            assert!(ours.pixels() == Some(&**theirs.dynamic()), "{:?} with {spec:?}", image::guess_format(file));
            matches!(ours, Picture::Pixels(_))
        };
        for file in files {
            let png_or_jpeg = !file.starts_with(b"RIFF");
            assert!(same(&Bytes::new(file.clone()), &plain));
            // A WebP file has no room for EXIF data without another kind of header.
            for orientation in (0..=9).filter(|_| png_or_jpeg) {
                let file = Bytes::new(turned(&file, orientation));
                assert_eq!(same(&file, &plain), !(2..=8).contains(&orientation), "turned {orientation}");
            }
            for spec in &toned {
                assert!(same(&Bytes::new(file.clone()), spec));
            }
        }
        assert!(original(&Bytes::new(b"no picture"), &plain, None).is_none());
    }

    #[test]
    fn small_copies_of_a_picture_are_free() {
        assert_eq!(extra((2000, 1500), (1000, 750)), 0);
        assert_eq!(extra((100, 100), (100, 100)), 40_000);
        assert_eq!(extra((10, 10), (100, 100)), 80_000 - 400);
        assert_eq!(extra((1, 1), (u32::MAX, u32::MAX)), u64::MAX - 4, "no overflow");
    }
}
