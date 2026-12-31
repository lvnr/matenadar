//! Preflight: print-readiness checks and typographic warnings (overflow,
//! safe-area margins, spine gutter, image resolution, black-ink colour checks,
//! missing glyphs, fallback fonts, widows and orphans).

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Mutex, OnceLock};

use serde::Serialize;
use typst::foundations::Label;
use typst::introspection::Introspector;
use typst::utils::PicoStr;

use crate::generate::NodeRange;
use crate::inspect::{Rect, What, lacks_glyph, paints, visit};
use crate::session::Session;

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

#[derive(Clone, Debug, Serialize)]
pub struct Issue {
    pub severity: Severity,
    /// A stable code: `overflow`, `text-in-margin`, `overlap`, `low-resolution`,
    /// `color-in-black-ink`, `missing-glyph`, `fallback-font`, `widow`,
    /// `orphan`, `missing-file`, `compiler`.
    pub code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    pub message: String,
}

#[derive(Clone, Debug)]
pub struct CheckOptions {
    /// Live text must stay this far inside the outer/top/bottom trim (default 0.25 in / 18 pt).
    pub safe_pt: f64,
    /// The spine-side inside margin; `None` scales by page count via [`spine_gutter`].
    pub gutter_pt: Option<f64>,
    /// Explicit asymmetric safe-area insets `(top, right, bottom, left)` in points.
    /// When set, overrides `safe_pt` and `gutter_pt` (ideal for covers, posters, slides,
    /// postcards, and social/Reels UI safe zones).
    pub safe_insets: Option<crate::session::Sides>,
    /// Raster images must reach this resolution at their printed size.
    pub min_ppi: f64,
    /// Hold the pages to a black-ink interior even when the document doesn't
    /// say it is one (`print.ink`).
    pub black_ink: bool,
    /// Flag bounding-box overlaps between distinct non-decorative placed text elements (default false).
    pub check_overlaps: bool,
}

impl Default for CheckOptions {
    fn default() -> Self {
        Self { safe_pt: 18.0, gutter_pt: None, safe_insets: None, min_ppi: 300.0, black_ink: false, check_overlaps: false }
    }
}

impl CheckOptions {
    /// Print-on-demand preset matching Amazon KDP's safe area (0.25 in),
    /// page-count-scaled inside gutter, and 300 PPI image minimum.
    pub fn kdp(pages: usize) -> Self {
        Self {
            safe_pt: 18.0,
            gutter_pt: Some(spine_gutter(pages)),
            safe_insets: None,
            min_ppi: 300.0,
            black_ink: false,
            check_overlaps: false,
        }
    }
}

/// Recommended minimum inside (spine) margin for a perfect-bound book by page
/// count, in points (0.375 in up to 150 pages, scaling up to 0.875 in).
pub fn spine_gutter(pages: usize) -> f64 {
    let inches = match pages {
        0..=150 => 0.375,
        151..=300 => 0.5,
        301..=500 => 0.625,
        501..=700 => 0.75,
        _ => 0.875,
    };
    inches * 72.0
}

pub fn check(s: &Session, opts: &CheckOptions) -> Vec<Issue> {
    let mut out = document_issues(s);
    let all: Vec<usize> = (1..=s.laid_out().len()).collect();
    out.extend(page_issues(s, opts, &all, None));
    out
}

/// What the document as a whole reports: problems generating it and the
/// compiler's warnings.
pub fn document_issues(s: &Session) -> Vec<Issue> {
    let mut out = Vec::new();
    for p in s.problems() {
        let code = if p.starts_with("missing file") { "missing-file" } else { "compiler" };
        out.push(Issue { severity: Severity::Error, code, page: None, node: None, message: p.clone() });
    }
    for w in s.warnings() {
        out.push(Issue { severity: Severity::Warning, code: "compiler", page: None, node: None, message: w.clone() });
    }
    out
}

/// The issues on some pages only, for an editor that checks again just
/// the pages an edit changed. Their neighbours are looked at too, since a
/// widow is known only from the page before.
pub fn check_pages(s: &Session, opts: &CheckOptions, pages: &BTreeSet<usize>) -> Vec<Issue> {
    let around: BTreeSet<usize> = pages.iter().flat_map(|&p| [p.saturating_sub(1), p, p + 1]).filter(|&p| p > 0).collect();
    page_issues(s, opts, &around.into_iter().collect::<Vec<_>>(), Some(pages))
}

/// Issues found on the pages `numbers` (some or all, in order), kept only
/// for `keep` when given.
fn page_issues(s: &Session, opts: &CheckOptions, numbers: &[usize], keep: Option<&BTreeSet<usize>>) -> Vec<Issue> {
    let mut out = Vec::new();

    // Frames whose text doesn't fit.
    let intro = s.layout().introspector();
    if let Some(label) = Label::new(PicoStr::intern("mt-overflow")) {
        for elem in intro.query(&typst::foundations::Selector::Label(label)).iter() {
            let value = elem.get_by_name("value").ok();
            let (id, over) = match value {
                Some(typst::foundations::Value::Dict(d)) => (
                    d.get("id").ok().map(|v| v.clone().cast::<typst::foundations::Str>().map(|s| s.to_string()).unwrap_or_default()),
                    d.get("over").ok().and_then(|v| v.clone().cast::<f64>().ok()).unwrap_or(0.0),
                ),
                _ => (None, 0.0),
            };
            let page = elem.location().and_then(|l| typst_layout::PagedIntrospector::page(intro, l)).map(|p| p.get());
            out.push(Issue {
                severity: Severity::Error,
                code: "overflow",
                page,
                node: id.clone(),
                message: format!("the text of {} runs {:.1} pt past its frame", id.as_deref().unwrap_or("a frame"), over),
            });
        }
    }

    let pages = s.laid_out();
    if !s.program().extras.overflows.is_empty() {
        for (i, p) in pages.iter().enumerate() {
            let page = i + 1;
            if keep.is_some_and(|k| !k.contains(&page)) {
                continue;
            }
            collect_overflows(&p.frame, page, &s.program().extras.overflows, &mut out);
        }
    }
    let gutter = opts.gutter_pt.unwrap_or_else(|| spine_gutter(pages.len()));
    let families = Families::of(s);
    // The families met, and whether the document names them.
    let mut named: HashMap<&str, bool> = HashMap::new();
    let mut fallback: BTreeMap<&str, BTreeSet<usize>> = BTreeMap::new();
    let mut margin_hits: BTreeMap<(usize, &str), usize> = BTreeMap::new();
    let mut text_boxes: BTreeMap<usize, BTreeMap<&str, Rect>> = BTreeMap::new();
    // Lines per paragraph per page, for widows and orphans.
    let mut lines: BTreeMap<&str, BTreeMap<usize, BTreeSet<i64>>> = BTreeMap::new();

    for &number in numbers {
        // The line the last run was on: a line's runs follow each other.
        let mut last_line: Option<(&str, i64)> = None;
        visit(s, number, &mut |item| match item.what {
            What::Text(text, baseline) => {
                let family = text.font.info().family.as_str();
                let (node, element) = item.node_and_element(s);
                if lacks_glyph(text) {
                    out.push(Issue {
                        severity: Severity::Error,
                        code: "missing-glyph",
                        page: Some(number),
                        node: node.map(|n| n.id.clone()),
                        message: format!("no font has a glyph in \"{}\" ({family})", text.text.trim()),
                    });
                }
                if !*named.entry(family).or_insert_with(|| families.contain(&family.to_lowercase())) {
                    fallback.entry(family).or_default().insert(number);
                }
                if !element.is_some_and(|e| e.kind == "decorative") && !text.text.trim().is_empty() {
                    let page = &pages[number - 1];
                    let (w, h) = (page.frame.width().to_pt(), page.frame.height().to_pt());
                    let r = item.rect;
                    let outside = if let Some(ins) = opts.safe_insets {
                        r.x0 < ins.left - 0.5 || r.x1 > w - ins.right + 0.5 || r.y0 < ins.top - 0.5 || r.y1 > h - ins.bottom + 0.5
                    } else {
                        let recto = number % 2 == 1;
                        let (left_min, right_min) = if recto { (gutter, opts.safe_pt) } else { (opts.safe_pt, gutter) };
                        r.x0 < left_min - 0.5 || r.x1 > w - right_min + 0.5 || r.y0 < opts.safe_pt - 0.5 || r.y1 > h - opts.safe_pt + 0.5
                    };
                    if outside {
                        // The element to move, or else the block that ran into the margin.
                        *margin_hits.entry((number, id_of(element.or(node)))).or_default() += 1;
                    }
                    if opts.check_overlaps
                        && let Some(el) = element
                        && !el.id.is_empty()
                    {
                        text_boxes.entry(number).or_default().entry(&el.id).and_modify(|existing| *existing = existing.join(r)).or_insert(r);
                    }
                }
                if let Some(n) = node
                    && n.kind == "p"
                {
                    let line = (n.id.as_str(), (baseline * 10.0).round() as i64);
                    if last_line != Some(line) {
                        last_line = Some(line);
                        lines.entry(line.0).or_default().entry(number).or_default().insert(line.1);
                    }
                }
            }
            What::Image { w, h, .. } => {
                if let Some((pw, ph)) = item.pixels(s) {
                    let ppi = (pw as f64 / (w / 72.0)).min(ph as f64 / (h / 72.0));
                    if ppi + 0.5 < opts.min_ppi && w > 1.0 && h > 1.0 {
                        out.push(Issue {
                            severity: Severity::Error,
                            code: "low-resolution",
                            page: Some(number),
                            node: item.node_and_element(s).0.map(|n| n.id.clone()),
                            message: format!("an image prints at {ppi:.0} ppi ({pw}×{ph} px over {:.2}×{:.2} in); {} needed", w / 72.0, h / 72.0, opts.min_ppi),
                        });
                    }
                }
            }
            What::Shape(_) => {}
        });
    }
    for ((page, id), n) in margin_hits {
        let message = if let Some(ins) = opts.safe_insets {
            format!(
                "{n} runs of live text sit outside the safe zone (top {:.1} pt, right {:.1} pt, bottom {:.1} pt, left {:.1} pt); mark art as decorative or move it",
                ins.top, ins.right, ins.bottom, ins.left
            )
        } else {
            format!(
                "{n} runs of live text sit closer than KDP allows to the trim ({:.3} in outside, {:.3} in at the spine); mark art as decorative or move it",
                opts.safe_pt / 72.0,
                gutter / 72.0
            )
        };
        out.push(Issue {
            severity: Severity::Error,
            code: "text-in-margin",
            page: Some(page),
            node: (!id.is_empty()).then(|| id.to_string()),
            message,
        });
    }
    if opts.check_overlaps {
        for (page, boxes) in text_boxes {
            let entries: Vec<(&str, Rect)> = boxes.into_iter().collect();
            for i in 0..entries.len() {
                let (a_id, a) = entries[i];
                for &(b_id, b) in &entries[i + 1..] {
                    let iw = a.x1.min(b.x1) - a.x0.max(b.x0);
                    let ih = a.y1.min(b.y1) - a.y0.max(b.y0);
                    if iw > 1.0 && ih > 1.0 {
                        out.push(Issue {
                            severity: Severity::Warning,
                            code: "overlap",
                            page: Some(page),
                            node: Some(b_id.to_string()),
                            message: format!("text elements \"{a_id}\" and \"{b_id}\" overlap"),
                        });
                    }
                }
            }
        }
    }
    for (family, pages) in fallback {
        out.push(Issue {
            severity: Severity::Warning,
            code: "fallback-font",
            page: pages.iter().next().copied(),
            node: None,
            message: format!("\"{family}\" is used but no style names it (a fallback for missing glyphs?) on pages {}", list(&pages)),
        });
    }
    for (id, per_page) in lines {
        if per_page.len() < 2 {
            continue;
        }
        let pages: Vec<(&usize, &BTreeSet<i64>)> = per_page.iter().collect();
        for pair in pages.windows(2) {
            let ((p0, l0), (p1, l1)) = (pair[0], pair[1]);
            if *p1 != p0 + 1 {
                continue;
            }
            if l0.len() == 1 {
                out.push(Issue { severity: Severity::Warning, code: "orphan", page: Some(*p0), node: Some(id.to_string()), message: format!("{id} leaves one line at the foot of page {p0}") });
            }
            if l1.len() == 1 {
                out.push(Issue { severity: Severity::Warning, code: "widow", page: Some(*p1), node: Some(id.to_string()), message: format!("{id} carries one line to the top of page {p1}") });
            }
        }
    }
    if opts.black_ink || s.document().black_ink() {
        out.extend(colour_issues(s, numbers));
    }
    if let Some(keep) = keep {
        out.retain(|i| i.page.is_some_and(|p| keep.contains(&p)));
    }
    out
}

static SEEN_COLOUR: OnceLock<Mutex<HashMap<u128, crate::tone::Colour>>> = OnceLock::new();

/// Clears cached picture-colour measurements (called by `evict_cache`).
pub fn clear_cache() {
    if let Some(seen) = SEEN_COLOUR.get()
        && let Ok(mut guard) = seen.lock()
    {
        guard.clear();
        guard.shrink_to_fit();
    }
}

/// On a black-ink interior, whatever is drawn in colour: a printer turns it
/// to grey with tones nobody chose. One issue per element (or node) and page.
fn colour_issues(s: &Session, numbers: &[usize]) -> Vec<Issue> {
    let mut hits: BTreeMap<(usize, &str), String> = BTreeMap::new();
    for &number in numbers {
        visit(s, number, &mut |item| {
            let what = match item.what {
                What::Text(text, _) => colour_of(&text.fill).map(|c| format!("text in {c}")),
                What::Shape(shape) => paints(shape).find_map(colour_of).map(|c| format!("a shape in {c}")),
                What::Image { image, .. } => picture_colour(s, image)
                    .filter(crate::tone::Colour::is_colour)
                    .map(|c| format!("a colour picture ({:.0}% of it clearly in colour)", c.share * 100.0)),
            };
            if let Some(what) = what {
                let (node, element) = item.node_and_element(s);
                hits.entry((number, id_of(element.or(node)))).or_insert(what);
            }
        });
    }
    hits.into_iter()
        .map(|((page, id), what)| Issue {
            severity: Severity::Error,
            code: "color-in-black-ink",
            page: Some(page),
            node: (!id.is_empty()).then(|| id.to_string()),
            message: format!("{what} on a black-ink page; give pictures a grey filter (\"filter\": {{\"gray\": true}}) and set type and shapes in greys"),
        })
        .collect()
}

/// A node's id, or nothing.
fn id_of(node: Option<&NodeRange>) -> &str {
    node.map_or("", |n| &n.id)
}

/// A paint's colour as `#rrggbb` (or `"spot color <name>"`) when it is not
/// a grey or non-printing spot plate (a gradient's first coloured stop).
fn colour_of(p: &typst::visualize::Paint) -> Option<String> {
    use typst::visualize::{Color, Paint, SpotColorantName};
    let check_color = |c: &Color| match c {
        Color::Spot(sp) => match &sp.colorant.name {
            None => None,
            Some(SpotColorantName::All) => {
                let rgb = sp.fallback().to_rgb();
                crate::tone::is_chromatic(rgb.red, rgb.green, rgb.blue).then(|| "spot color all".to_string())
            }
            Some(SpotColorantName::Custom(name)) => Some(format!("spot color {name}")),
        },
        Color::Process(pc) => {
            let rgb = pc.to_rgb();
            crate::tone::is_chromatic(rgb.red, rgb.green, rgb.blue).then(|| {
                format!(
                    "#{:02x}{:02x}{:02x}",
                    (rgb.red * 255.0).round() as u8,
                    (rgb.green * 255.0).round() as u8,
                    (rgb.blue * 255.0).round() as u8
                )
            })
        }
    };
    match p {
        Paint::Solid(c) => check_color(c),
        Paint::Gradient(g) => g.stops_ref().iter().find_map(|(c, _)| check_color(c)),
        Paint::Tiling(_) => None,
    }
}

/// How much colour a picture holds, measured once per picture: a raster's
/// pixels, or a drawing rendered small.
fn picture_colour(s: &Session, image: &typst::visualize::Image) -> Option<crate::tone::Colour> {
    // Lazy raster placeholder: a grayscale filter mathematically produces 0% colour
    // without needing to decode a single pixel!
    if let Some(spec) = crate::lazy_images::lookup(image, &s.program().extras.lazy_images) {
        if spec.filter.as_ref().is_some_and(|f| f.gray) {
            return Some(crate::tone::Colour { share: 0.0, mean: 0.0 });
        }
        let key = typst::utils::hash128(&(&spec.path, spec.version, spec.filter.is_some()));
        let seen = SEEN_COLOUR.get_or_init(Default::default);
        if let Some(c) = seen.lock().ok()?.get(&key) {
            return Some(*c);
        }
        // Only decode when an unfiltered picture sits on a black-ink book.
        let raw = s.files().read(&spec.path)?;
        let img = image::load_from_memory(&raw).ok()?;
        let colour = crate::tone::colour(&img);
        if let Ok(mut guard) = seen.lock() {
            if guard.len() > 4096 {
                guard.clear();
            }
            guard.insert(key, colour);
        }
        return Some(colour);
    }

    let key = typst::utils::hash128(image);
    let seen = SEEN_COLOUR.get_or_init(Default::default);
    if let Some(c) = seen.lock().ok()?.get(&key) {
        return Some(*c);
    }
    let colour = match image.kind() {
        typst::visualize::ImageKind::Raster(r) => crate::tone::colour(r.dynamic()),
        _ => {
            // A drawing: rendered with its longest side about 256 pixels.
            use typst::layout::{Abs, Frame, FrameItem, Point, Size};
            let longest = image.width().max(image.height()).max(1.0);
            let k = 256.0 / longest;
            let size = Size::new(Abs::pt(image.width() * k), Abs::pt(image.height() * k));
            let mut frame = Frame::hard(size);
            frame.push(Point::zero(), FrameItem::Image(image.clone(), size, typst::syntax::Span::detached()));
            let page = typst_layout::Page {
                frame,
                bleed: Default::default(),
                fill: typst::foundations::Smart::Custom(None),
                numbering: None,
                supplement: Default::default(),
                number: 1,
            };
            let px = typst_render::render(&page, &typst_render::RenderOptions { pixel_per_pt: typst::utils::Scalar::new(1.0), render_bleed: false });
            let img = image::RgbaImage::from_raw(px.width(), px.height(), px.data().to_vec())?;
            crate::tone::colour(&image::DynamicImage::ImageRgba8(img))
        }
    };
    if let Ok(mut guard) = seen.lock() {
        if guard.len() > 4096 {
            guard.clear();
        }
        guard.insert(key, colour);
    }
    Some(colour)
}

fn collect_overflows(frame: &typst::layout::Frame, page: usize, specs: &HashMap<u64, (String, f64)>, out: &mut Vec<Issue>) {
    for (_, item) in frame.items() {
        if let typst::layout::FrameItem::Group(g) = item {
            if let Some((id, limit)) = g
                .label
                .and_then(|l| u64::from_str_radix(l.resolve().as_str().strip_prefix("mt-ov-")?, 16).ok())
                .and_then(|k| specs.get(&k))
            {
                let over = g.frame.height().to_pt() - limit;
                if over > 0.5 {
                    out.push(Issue {
                        severity: Severity::Error,
                        code: "overflow",
                        page: Some(page),
                        node: Some(id.clone()),
                        message: format!("the text of {id} runs {:.1} pt past its frame", over),
                    });
                }
            }
            collect_overflows(&g.frame, page, specs, out);
        }
    }
}

fn list(pages: &BTreeSet<usize>) -> String {
    let v: Vec<String> = pages.iter().take(12).map(|p| p.to_string()).collect();
    if pages.len() > 12 { format!("{}…", v.join(", ")) } else { v.join(", ") }
}

/// The font families a document names (lowercase), also by the names Typst
/// knows them by. Nearly always the design names all that is met, so what
/// the content sets itself is only read for a family the design doesn't name.
struct Families<'a> {
    s: &'a Session,
    in_design: BTreeSet<String>,
    in_content: OnceCell<BTreeSet<String>>,
}

impl<'a> Families<'a> {
    fn of(s: &'a Session) -> Self {
        let d = &s.document().design;
        let mut out = BTreeSet::new();
        for stack in d.fonts.values() {
            out.extend(stack.families().into_iter().map(str::to_lowercase));
        }
        let found = stacks(d, |on_style, on_text| matenadar_model::walk::visit_design_styles(d, on_style, on_text));
        out.extend(found);
        Self { s, in_design: with_known_names(s, out), in_content: OnceCell::new() }
    }

    fn contain(&self, family: &str) -> bool {
        self.in_design.contains(family) || self.in_content.get_or_init(|| self.read_content()).contains(family)
    }

    fn read_content(&self) -> BTreeSet<String> {
        let doc = self.s.document();
        let mut out = stacks(&doc.design, |on_style, on_text| matenadar_model::walk::visit_content_styles(doc, on_style, on_text));
        // Component templates hold raw JSON; scan them if any exist.
        for comp in doc.design.components.values() {
            for v in comp.elements.iter().chain(comp.blocks.iter()) {
                scan_component_fonts(v, &mut out);
            }
        }
        with_known_names(self.s, out)
    }
}

fn with_known_names(s: &Session, mut families: BTreeSet<String>) -> BTreeSet<String> {
    let resolved: Vec<String> = families.iter().filter_map(|f| s.fonts().resolve(f)).map(|f| f.to_lowercase()).collect();
    families.extend(resolved);
    families
}

type OnStyle<'a, 'f> = &'f mut dyn FnMut(&'a matenadar_model::Style);
type OnText<'a, 'f> = &'f mut dyn FnMut(&'a matenadar_model::style::TextStyle);

/// The families of the font stacks a visit of styles meets, the design's
/// named stacks expanded.
fn stacks<'a>(d: &matenadar_model::style::Design, visit: impl FnOnce(OnStyle<'a, '_>, OnText<'a, '_>)) -> BTreeSet<String> {
    let out = std::cell::RefCell::new(BTreeSet::new());
    let add_stack = |f: &matenadar_model::style::FontStack| {
        let mut set = out.borrow_mut();
        for fam in f.families() {
            match d.fonts.get(fam) {
                Some(named) => set.extend(named.families().into_iter().map(|x| x.to_lowercase())),
                None => {
                    set.insert(fam.to_lowercase());
                }
            }
        }
    };
    visit(
        &mut |st| {
            if let Some(dc) = &st.drop_cap
                && let Some(f) = &dc.font
            {
                add_stack(f);
            }
        },
        &mut |t| {
            if let Some(f) = &t.font {
                add_stack(f);
            }
        },
    );
    out.into_inner()
}

fn scan_component_fonts(v: &serde_json::Value, out: &mut BTreeSet<String>) {
    match v {
        serde_json::Value::Object(map) => {
            for (k, child) in map {
                if k == "font" {
                    match child {
                        serde_json::Value::String(s) => {
                            out.insert(s.to_lowercase());
                        }
                        serde_json::Value::Array(arr) => {
                            for item in arr {
                                if let Some(s) = item.as_str() {
                                    out.insert(s.to_lowercase());
                                }
                            }
                        }
                        _ => {}
                    }
                } else {
                    scan_component_fonts(child, out);
                }
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                scan_component_fonts(item, out);
            }
        }
        _ => {}
    }
}
