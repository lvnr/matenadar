//! What landed where: every glyph, image and shape on every page, traced
//! back to the document node it came from.

use std::collections::HashMap;

use serde::Serialize;
use typst::layout::{Frame, FrameItem, Point, Size, Transform};
use typst::syntax::Span;

use crate::session::{Session, SpanLoc};

/// A rectangle in points from the trim's top-left corner.
#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
pub struct Rect {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

impl Rect {
    fn union(self, o: Rect) -> Rect {
        Rect { x0: self.x0.min(o.x0), y0: self.y0.min(o.y0), x1: self.x1.max(o.x1), y1: self.y1.max(o.y1) }
    }

    fn of(points: &[Point]) -> Rect {
        let xs = points.iter().map(|p| p.x.to_pt());
        let ys = points.iter().map(|p| p.y.to_pt());
        Rect {
            x0: xs.clone().fold(f64::INFINITY, f64::min),
            x1: xs.fold(f64::NEG_INFINITY, f64::max),
            y0: ys.clone().fold(f64::INFINITY, f64::min),
            y1: ys.fold(f64::NEG_INFINITY, f64::max),
        }
    }
}

#[derive(Clone, Debug)]
pub enum Kind {
    /// A glyph run: its text, font family and size, and whether a glyph is
    /// missing from the font (`.notdef`).
    Text { text: String, family: String, size: f64, missing: bool, baseline: f64, fill: typst::visualize::Paint },
    /// An image: pixel size (none for vector images) and placed size in points.
    Image { px: Option<(u32, u32)>, w: f64, h: f64, image: typst::visualize::Image },
    /// A shape, with the paints it is drawn with (fill, stroke).
    Shape { paints: Vec<typst::visualize::Paint> },
}

#[derive(Clone, Debug)]
pub struct Item {
    pub page: usize,
    pub rect: Rect,
    pub kind: Kind,
    pub span: Span,
    /// The innermost document node that made it, and that node's kind.
    pub node: Option<(String, &'static str)>,
    /// The innermost placed element it belongs to, and that element's kind.
    pub element: Option<(String, &'static str)>,
    /// Every node it belongs to, innermost first.
    pub ancestors: Vec<(String, &'static str)>,
}

/// Every item on every page.
pub fn items(s: &Session) -> Vec<Item> {
    items_on_opts(s, 1..=s.layout().pages().len(), true)
}

/// The items on some pages (1-based; pages past the end are skipped).
pub fn items_on(s: &Session, pages: impl IntoIterator<Item = usize>) -> Vec<Item> {
    items_on_opts(s, pages, true)
}

/// Like [`items_on`], allowing callers (such as `check`) that don't inspect
/// `ancestors` to skip per-item `Vec` allocations.
pub fn items_on_opts(s: &Session, pages: impl IntoIterator<Item = usize>, include_ancestors: bool) -> Vec<Item> {
    let mut out = Vec::new();
    let all = s.layout().pages();
    let spans = s.span_index();
    for page in pages {
        if let Some(p) = page.checked_sub(1).and_then(|i| all.get(i)) {
            walk(s, spans, &p.frame, Transform::identity(), None, page, include_ancestors, &mut out);
        }
    }
    out
}

impl Rect {
    pub fn contains(&self, x: f64, y: f64, slop: f64) -> bool {
        x >= self.x0 - slop && x <= self.x1 + slop && y >= self.y0 - slop && y <= self.y1 + slop
    }

    pub fn area(&self) -> f64 {
        (self.x1 - self.x0).max(0.0) * (self.y1 - self.y0).max(0.0)
    }

    pub fn join(self, o: Rect) -> Rect {
        self.union(o)
    }
}

#[allow(clippy::type_complexity)]
fn resolve_span(
    s: &Session,
    spans: &HashMap<Span, SpanLoc>,
    span: Span,
    include_ancestors: bool,
) -> (Option<(String, &'static str)>, Option<(String, &'static str)>, Vec<(String, &'static str)>) {
    let Some(loc) = spans.get(&span) else {
        return (None, None, Vec::new());
    };
    let Some(map) = s.generated().map_for(loc.file) else {
        return (None, None, Vec::new());
    };
    let mut node = None;
    let mut element = None;
    let mut ancestors = Vec::new();
    for n in map.nodes_at(loc.offset) {
        if node.is_none() {
            node = Some((n.id.clone(), n.kind));
        }
        if element.is_none() && n.placed {
            element = Some((n.id.clone(), n.kind));
        }
        if include_ancestors {
            ancestors.push((n.id.clone(), n.kind));
        } else if node.is_some() && element.is_some() {
            break;
        }
    }
    (node, element, ancestors)
}

fn corners(at: Point, size: Size, ts: Transform) -> Rect {
    let pts = [
        at,
        Point::new(at.x + size.x, at.y),
        Point::new(at.x, at.y + size.y),
        Point::new(at.x + size.x, at.y + size.y),
    ];
    Rect::of(&pts.map(|p| p.transform(ts)))
}

/// What is drawn of `rect` inside a clipping region, if anything.
fn cut(rect: Rect, clip: Option<Rect>) -> Option<Rect> {
    let Some(c) = clip else { return Some(rect) };
    let r = Rect { x0: rect.x0.max(c.x0), y0: rect.y0.max(c.y0), x1: rect.x1.min(c.x1), y1: rect.y1.min(c.y1) };
    (r.x0 < r.x1 && r.y0 < r.y1).then_some(r)
}

/// The items in a frame, in page coordinates; a group that clips (a cropped
/// picture, a clipped frame) cuts what is inside it to its own bounds.
#[allow(clippy::too_many_arguments)]
fn walk(
    s: &Session,
    spans: &HashMap<Span, SpanLoc>,
    frame: &Frame,
    ts: Transform,
    clip: Option<Rect>,
    page: usize,
    include_ancestors: bool,
    out: &mut Vec<Item>,
) {
    for (pos, item) in frame.items() {
        match item {
            FrameItem::Group(group) => {
                let ts = ts.pre_concat(Transform::translate(pos.x, pos.y)).pre_concat(group.transform);
                let clip = match &group.clip {
                    Some(_) => match cut(corners(Point::zero(), group.frame.size(), ts), clip) {
                        Some(c) => Some(c),
                        None => continue,
                    },
                    None => clip,
                };
                walk(s, spans, &group.frame, ts, clip, page, include_ancestors, out);
            }
            FrameItem::Text(text) => {
                let width = text.glyphs.iter().map(|g| g.x_advance.at(text.size)).sum::<typst::layout::Abs>();
                let size = text.size;
                let metrics = text.font.metrics();
                let top = Point::new(pos.x, pos.y - metrics.ascender.at(size));
                let Some(rect) = cut(corners(top, Size::new(width, metrics.ascender.at(size) - metrics.descender.at(size)), ts), clip) else { continue };
                let span = text.glyphs.first().map(|g| g.span.0).unwrap_or(Span::detached());
                let missing = text.glyphs.iter().any(|g| g.id == 0);
                let (node, element, ancestors) = resolve_span(s, spans, span, include_ancestors);
                out.push(Item {
                    page,
                    rect,
                    kind: Kind::Text {
                        text: text.text.to_string(),
                        family: text.font.info().family.clone(),
                        size: size.to_pt(),
                        missing,
                        baseline: Point::new(pos.x, pos.y).transform(ts).y.to_pt(),
                        fill: text.fill.clone(),
                    },
                    span,
                    node,
                    element,
                    ancestors,
                });
            }
            FrameItem::Image(image, size, span) => {
                let px = match image.kind() {
                    typst::visualize::ImageKind::Raster(r) => Some((r.width(), r.height())),
                    _ => crate::lazy_images::lookup(image, &s.generated().lazy_images).map(|spec| (spec.width, spec.height)),
                };
                let drawn = corners(*pos, *size, ts);
                // The placed size, after any scaling of the groups above it (all of it, cropped or not).
                let (w, h) = (drawn.x1 - drawn.x0, drawn.y1 - drawn.y0);
                let (w, h) = if is_rotated(ts) { (size.x.to_pt() * scale_of(ts), size.y.to_pt() * scale_of(ts)) } else { (w, h) };
                let Some(rect) = cut(drawn, clip) else { continue };
                let kind = Kind::Image { px, w, h, image: image.clone() };
                let (node, element, ancestors) = resolve_span(s, spans, *span, include_ancestors);
                out.push(Item { page, rect, kind, span: *span, node, element, ancestors });
            }
            FrameItem::Shape(shape, span) => {
                let b = fast_shape_bbox(shape);
                let Some(rect) = cut(corners(*pos + b.min, Size::new(b.max.x - b.min.x, b.max.y - b.min.y), ts), clip) else { continue };
                let paints = shape.fill.iter().cloned().chain(shape.stroke.iter().map(|s| s.paint.clone())).collect();
                let (node, element, ancestors) = resolve_span(s, spans, *span, include_ancestors);
                out.push(Item { page, rect, kind: Kind::Shape { paints }, span: *span, node, element, ancestors });
            }
            _ => {}
        }
    }
}

/// Fast zero-allocation bounding box of a `Shape` (including half-stroke outset).
/// Avoids Typst's `Curve::bbox(Some(stroke))` which calls `kurbo::stroke()` with
/// tolerance 0.01 on every glyph contour (taking seconds on decorative outlines).
pub(crate) fn fast_shape_bbox(shape: &typst::visualize::Shape) -> typst::layout::Rect {
    use typst::layout::Abs;
    use typst::visualize::{CurveItem, Geometry};

    let half_stroke = shape.stroke.as_ref().map(|s| s.thickness * 0.5).unwrap_or(Abs::zero());
    match &shape.geometry {
        Geometry::Line(end) => {
            let min = end.min(Point::zero());
            let max = end.max(Point::zero());
            typst::layout::Rect::new(
                Point::new(min.x - half_stroke, min.y - half_stroke),
                Point::new(max.x + half_stroke, max.y + half_stroke),
            )
        }
        Geometry::Rect(size) => {
            let min = size.to_point().min(Point::zero());
            let max = size.to_point().max(Point::zero());
            typst::layout::Rect::new(
                Point::new(min.x - half_stroke, min.y - half_stroke),
                Point::new(max.x + half_stroke, max.y + half_stroke),
            )
        }
        Geometry::Curve(curve) => {
            if curve.0.is_empty() {
                return typst::layout::Rect::new(Point::zero(), Point::zero());
            }
            let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
            let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
            let mut cur = (0.0f64, 0.0f64);
            let mut start = (0.0f64, 0.0f64);
            for item in &curve.0 {
                match *item {
                    CurveItem::Move(p) => {
                        cur = (p.x.to_raw(), p.y.to_raw());
                        start = cur;
                        min_x = min_x.min(cur.0);
                        max_x = max_x.max(cur.0);
                        min_y = min_y.min(cur.1);
                        max_y = max_y.max(cur.1);
                    }
                    CurveItem::Line(p) => {
                        cur = (p.x.to_raw(), p.y.to_raw());
                        min_x = min_x.min(cur.0);
                        max_x = max_x.max(cur.0);
                        min_y = min_y.min(cur.1);
                        max_y = max_y.max(cur.1);
                    }
                    CurveItem::Cubic(c1, c2, p3) => {
                        let p0 = cur;
                        let p1 = (c1.x.to_raw(), c1.y.to_raw());
                        let p2 = (c2.x.to_raw(), c2.y.to_raw());
                        let p3 = (p3.x.to_raw(), p3.y.to_raw());
                        min_x = min_x.min(p3.0);
                        max_x = max_x.max(p3.0);
                        min_y = min_y.min(p3.1);
                        max_y = max_y.max(p3.1);
                        if p1.0 < min_x || p1.0 > max_x || p2.0 < min_x || p2.0 > max_x {
                            cubic_extrema_1d(p0.0, p1.0, p2.0, p3.0, &mut min_x, &mut max_x);
                        }
                        if p1.1 < min_y || p1.1 > max_y || p2.1 < min_y || p2.1 > max_y {
                            cubic_extrema_1d(p0.1, p1.1, p2.1, p3.1, &mut min_y, &mut max_y);
                        }
                        cur = p3;
                    }
                    CurveItem::Close => {
                        cur = start;
                    }
                }
            }
            if !min_x.is_finite() {
                return typst::layout::Rect::new(Point::zero(), Point::zero());
            }
            let pad = half_stroke.to_raw();
            typst::layout::Rect::new(
                Point::new(Abs::raw(min_x - pad), Abs::raw(min_y - pad)),
                Point::new(Abs::raw(max_x + pad), Abs::raw(max_y + pad)),
            )
        }
    }
}

/// Updates `[min, max]` with exact interior extrema of a 1D cubic Bezier `(p0, p1, p2, p3)`.
#[inline]
fn cubic_extrema_1d(p0: f64, p1: f64, p2: f64, p3: f64, min: &mut f64, max: &mut f64) {
    let a = -p0 + 3.0 * p1 - 3.0 * p2 + p3;
    let b = 2.0 * (p0 - 2.0 * p1 + p2);
    let c = p1 - p0;
    let mut eval = |t: f64| {
        if t > 0.0 && t < 1.0 {
            let u = 1.0 - t;
            let v = u * u * u * p0 + 3.0 * u * u * t * p1 + 3.0 * u * t * t * p2 + t * t * t * p3;
            if v < *min { *min = v; }
            if v > *max { *max = v; }
        }
    };
    if a.abs() < 1e-12 {
        if b.abs() > 1e-12 {
            eval(-c / b);
        }
        return;
    }
    let disc = b * b - 4.0 * a * c;
    if disc >= 0.0 {
        let s = disc.sqrt();
        eval((-b - s) / (2.0 * a));
        eval((-b + s) / (2.0 * a));
    }
}

fn is_rotated(ts: Transform) -> bool {
    ts.ky.get().abs() > 1e-9 || ts.kx.get().abs() > 1e-9
}

fn scale_of(ts: Transform) -> f64 {
    (ts.sx.get() * ts.sx.get() + ts.ky.get() * ts.ky.get()).sqrt()
}

/// One node's extent on one page.
#[derive(Clone, Debug, Serialize)]
pub struct Placed {
    pub id: String,
    pub kind: &'static str,
    pub rect: Rect,
}

#[derive(Clone, Debug, Serialize)]
pub struct PageReport {
    pub page: usize,
    /// The page number as printed (`"iv"`, `"12"`).
    pub label: String,
    pub width: f64,
    pub height: f64,
    pub nodes: Vec<Placed>,
}

/// Every page and the nodes on it, with their extents: what an agent reads
/// to know what is where.
pub fn report(s: &Session) -> Vec<PageReport> {
    report_on(s, None)
}

/// What `report` says of some pages only (1-based, in page order; pages past
/// the end are skipped), or of every page when `wanted` is None. Only those
/// pages are walked, so asking after one page of a long book costs one page.
pub fn report_on(s: &Session, wanted: Option<&[usize]>) -> Vec<PageReport> {
    let all = s.layout().pages();
    let numbers: Vec<usize> = match wanted {
        Some(w) => {
            let mut v: Vec<usize> = w.iter().copied().filter(|&n| n >= 1 && n <= all.len()).collect();
            v.sort_unstable();
            v.dedup();
            v
        }
        None => (1..=all.len()).collect(),
    };
    let mut pages: Vec<PageReport> = numbers
        .iter()
        .map(|&n| {
            let p = &all[n - 1];
            PageReport { page: n, label: p.number.to_string(), width: p.frame.width().to_pt(), height: p.frame.height().to_pt(), nodes: Vec::new() }
        })
        .collect();
    let mut page_indices: Vec<HashMap<String, usize>> = vec![HashMap::new(); pages.len()];
    for item in items_on(s, numbers.iter().copied()) {
        let Ok(i) = numbers.binary_search(&item.page) else { continue };
        let page = &mut pages[i];
        let idx_map = &mut page_indices[i];
        // Outermost first, so frames come before what is in them.
        for (id, kind) in item.ancestors.iter().rev() {
            if let Some(&pos) = idx_map.get(id) {
                page.nodes[pos].rect = page.nodes[pos].rect.union(item.rect);
            } else {
                let pos = page.nodes.len();
                idx_map.insert(id.clone(), pos);
                page.nodes.push(Placed { id: id.clone(), kind, rect: item.rect });
            }
        }
    }
    for p in &mut pages {
        for n in &mut p.nodes {
            n.rect = Rect { x0: r2(n.rect.x0), y0: r2(n.rect.y0), x1: r2(n.rect.x1), y1: r2(n.rect.y1) };
        }
    }
    pages
}

fn r2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}
