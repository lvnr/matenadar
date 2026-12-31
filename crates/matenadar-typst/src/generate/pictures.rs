//! Pictures: tone filters, spreads across two pages, and figure numbers.

use matenadar_model::block::Figure;
use matenadar_model::element::{Crop, Filter};
use matenadar_model::style::Master;
use matenadar_model::units::num;
use matenadar_model::{Length, Spread};

use super::Gen;
use super::typ::str_lit;

/// Filtered pictures, kept across layouts (the generator runs on every
/// edit): source path, its version, the filter and opacity → new bytes.
type Toned = ((String, u128, String), Vec<u8>, &'static str);

/// What the cache of filtered pictures may hold, in bytes.
const TONED_BYTES: usize = 192 << 20;

/// Clears cached filtered/faded pictures (called by `evict_cache`).
pub fn clear_caches() {
    if let Some(c) = TONED_CACHE.get()
        && let Ok(mut guard) = c.lock()
    {
        guard.clear();
        guard.shrink_to_fit();
    }
    super::elements::clear_faded_cache();
}

static TONED_CACHE: std::sync::OnceLock<std::sync::Mutex<Vec<Toned>>> = std::sync::OnceLock::new();

impl Gen<'_> {
    /// The filter a raster picture is drawn with: its own, or the book's
    /// (`print.filter`), unless that changes nothing.
    pub fn filter_for(&self, own: Option<&Filter>, path: &str) -> Option<Filter> {
        if path.to_lowercase().ends_with(".svg") {
            return None;
        }
        let f = own.or(self.doc.print.as_ref().and_then(|p| p.filter.as_ref()))?;
        (!f.is_identity()).then(|| f.clone())
    }

    /// `path` (an asset) with `filter` applied and its alpha scaled by
    /// `opacity`, as a file the compiler serves; `None` when it can't be read.
    pub fn toned(&mut self, path: &str, filter: &Filter, opacity: f64) -> Option<String> {
        let spec = format!("{}|{}", serde_json::to_string(filter).unwrap_or_default(), (opacity * 1000.0).round());
        let key = (path.to_string(), self.assets.version(path)?, spec);
        let cache = TONED_CACHE.get_or_init(Default::default);
        if let Some((_, data, ext)) = cache.lock().ok()?.iter().find(|(k, _, _)| *k == key).cloned() {
            return Some(self.file(ext, data));
        }
        let bytes = self.assets.read(path)?;
        let (data, ext) = crate::tone::apply_with_opacity(&bytes, Some(filter), opacity)?;
        if let Ok(mut c) = cache.lock() {
            c.push((key, data.clone(), ext));
            let mut total: usize = c.iter().map(|e| e.1.len()).sum();
            while total > TONED_BYTES && c.len() > 1 {
                total -= c.remove(0).1.len();
            }
        }
        Some(self.file(ext, data))
    }

    /// Returns a lazy dimension-exact SVG placeholder path for any valid raster
    /// asset (deferring decoding, filtering, masking, and opacity until page render
    /// or PDF export), or falls back to the eager path for SVGs / unreadable headers.
    pub fn picture_with_mask(
        &mut self,
        path: &str,
        own: Option<&Filter>,
        opacity: f64,
        mask: Option<crate::tone::ResolvedImageMask>,
    ) -> String {
        let mask = mask.filter(|m| !m.is_empty());
        if path.to_lowercase().ends_with(".svg") {
            if opacity < 1.0 {
                return self.faded(path, opacity).unwrap_or_else(|| path.to_string());
            }
            return path.to_string();
        }
        let filter = self.filter_for(own, path);
        if let Some(info) = self.assets.header_info(path) {
            let version = self.assets.version(path).unwrap_or(0);
            let filter_str = filter.as_ref().and_then(|f| serde_json::to_string(f).ok()).unwrap_or_default();
            let op_milli = (opacity * 1000.0).round() as i64;
            let mask_hash = mask.as_ref().map(|m| typst::utils::hash128(&format!("{m:?}")));
            let spec_id = typst::utils::hash128(&(path, version, &filter_str, op_milli, info.width, info.height, mask_hash));
            let spec = crate::lazy_images::LazyImageSpec {
                path: path.to_string(),
                width: info.width,
                height: info.height,
                dpi: info.dpi,
                filter,
                opacity,
                version,
                mask,
            };
            let svg = crate::lazy_images::placeholder_svg(&spec, spec_id);
            let svg_hash = typst::utils::hash128(&svg);
            self.extras.lazy_images.insert(svg_hash, spec);
            return self.file("svg", svg);
        }
        if let Some(m) = mask {
            if let Some(raw) = self.assets.read(path) {
                let mask_bytes = m.mask_src.as_deref().and_then(|ms| self.assets.read(ms));
                if let Some((data, ext)) = crate::tone::apply_with_mask(
                    &raw,
                    filter.as_ref(),
                    opacity,
                    Some(&m),
                    mask_bytes.as_deref(),
                ) {
                    return self.file(ext, data);
                }
            }
        }
        match filter {
            Some(f) => self.toned(path, &f, opacity).unwrap_or_else(|| path.to_string()),
            None if opacity < 1.0 => self.faded(path, opacity).unwrap_or_else(|| path.to_string()),
            None => path.to_string(),
        }
    }

    pub fn picture_with_opacity(&mut self, path: &str, own: Option<&Filter>, opacity: f64) -> String {
        self.picture_with_mask(path, own, opacity, None)
    }

    /// A picture's path as the compiler should draw it: a lazy placeholder for
    /// rasters, or the asset / filtered copy otherwise.
    pub fn picture(&mut self, src: &str, own: Option<&Filter>) -> Option<String> {
        let path = self.asset(src)?;
        Some(self.picture_with_opacity(&path, own, 1.0))
    }

    /// One page of a spread: its part of the picture, from the bleed's
    /// corner. The verso shows the left of the picture, the recto the right;
    /// a side with its own picture shows all of that.
    pub fn spread_part(&mut self, s: &Spread, m: &Master, recto: bool) {
        let side = if recto { &s.right } else { &s.left };
        let pt = |l: Option<Length>, d: f64| l.and_then(|v| v.pt()).unwrap_or(d);
        let (pw, ph) = (pt(m.width, 432.0), pt(m.height, 648.0));
        let b = pt(m.bleed, 0.0);
        let own = side.src.is_some();
        let Some(src) = side.src.as_deref().or(s.src.as_deref()) else { return };
        let filter = side.filter.as_ref().or(s.filter.as_ref());
        let Some(orig_path) = self.asset(src) else { return };
        let path = self.picture_with_opacity(&orig_path, filter, 1.0);
        let crop = side.crop.or(if own { None } else { s.crop }).unwrap_or(Crop { x: 0.0, y: 0.0, w: 1.0, h: 1.0 });
        let (fx, fy) = side.focus.or(s.focus).unwrap_or((0.5, 0.5));
        let (fx, fy) = (fx.clamp(0.0, 1.0), fy.clamp(0.0, 1.0));
        // What the picture covers, and where this page's window starts in it.
        let half = b + pw;
        let full_h = ph + 2.0 * b;
        let (total, from) = if own {
            (half, 0.0)
        } else {
            let g = pt(s.gutter, 0.0).clamp(0.0, pw / 2.0);
            let total = 2.0 * (half - g);
            (total, if recto { total - half } else { 0.0 })
        };
        let px_x = if recto { 0.0 } else { -b };
        let px_y = -b;
        // Fast path: when header dimensions are known, compute exact placement in Rust
        // (eliminating `context { measure(image(src)) }` introspection on every spread page).
        if let Some(info) = self.assets.header_info(&orig_path)
            && crop.w > 0.0
            && crop.h > 0.0
        {
            let (nw, nh) = (info.width as f64, info.height as f64);
            let (cw, ch) = (nw * crop.w, nh * crop.h);
            let scale = (total / cw).max(full_h / ch);
            let ox = (cw * scale - total) * fx;
            let oy = (ch * scale - full_h) * fy;
            let dx = -nw * crop.x * scale - ox - from;
            let dy = -nh * crop.y * scale - oy;
            let (sw, sh) = (nw * scale, nh * scale);
            self.put(format_args!(
                "#place(top + left, dx: {}pt, dy: {}pt, box(width: {}pt, height: {}pt, clip: true, place(top + left, dx: {}pt, dy: {}pt, image({}, width: {}pt, height: {}pt, fit: \"stretch\"))))\n",
                num(px_x),
                num(px_y),
                num(half),
                num(full_h),
                num(dx),
                num(dy),
                str_lit(&path),
                num(sw),
                num(sh),
            ));
            return;
        }
        self.put(format_args!(
            "#place(top + left, dx: {}pt, dy: {}pt, mt-spread-part({p}, ({}, {}, {}, {}), ({}, {}), ({}pt, {}pt), {}pt, ({}pt, {}pt), (w, h) => image({p}, width: w, height: h, fit: \"stretch\")))\n",
            num(px_x),
            num(px_y),
            num(crop.x),
            num(crop.y),
            num(crop.w),
            num(crop.h),
            num(fx),
            num(fy),
            num(total),
            num(full_h),
            num(from),
            num(half),
            num(full_h),
            p = str_lit(&path),
        ));
    }

    /// The number and label of a figure the design numbers:
    /// `("3.2", "Figure 3.2")`.
    pub fn figure_number(&self, f: &Figure) -> Option<(String, String)> {
        self.fig_numbers.get(&matenadar_model::figures::key(f)).cloned()
    }

    /// The marker the list of figures and references find a numbered
    /// figure by.
    pub fn figure_marker(&mut self, f: &Figure, number: &str, label: &str) {
        let caption = matenadar_model::figures::list_caption(f);
        self.put(format_args!(
            "#metadata((id: {}, number: {}, label: {}, caption: {})) <mt-fig>",
            str_lit(f.id.as_deref().unwrap_or("")),
            str_lit(number),
            str_lit(label),
            str_lit(caption.trim())
        ));
    }
}
