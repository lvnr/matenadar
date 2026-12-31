//! What landed where: every glyph, image and shape on every page, traced
//! back to the document node it came from.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use serde::Serialize;
use typst::layout::{Frame, FrameItem, Point, Size, Transform};
use typst::syntax::Span;
use typst::text::TextItem;
use typst::visualize::{Image, Shape};

use crate::generate::NodeRange;
use crate::session::Session;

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
    items_on_opts(s, 1..=s.laid_out().len(), true)
}

/// The items on some pages (1-based; pages past the end are skipped).
pub fn items_on(s: &Session, pages: impl IntoIterator<Item = usize>) -> Vec<Item> {
    items_on_opts(s, pages, true)
}

/// Like [`items_on`], allowing callers that don't inspect `ancestors` to skip
/// per-item `Vec` allocations.
pub fn items_on_opts(s: &Session, pages: impl IntoIterator<Item = usize>, include_ancestors: bool) -> Vec<Item> {
    let mut out = Vec::new();
    for page in pages {
        visit(s, page, &mut |f| out.push(f.item(s, page, include_ancestors)));
    }
    out
}

/// Something drawn on a page, as the layout has it: an [`Item`] before its
/// words and its nodes' names are copied. Which nodes it belongs to is
/// looked up when asked for.
pub(crate) struct Found<'a> {
    pub rect: Rect,
    pub what: What<'a>,
    pub span: Span,
}

pub(crate) enum What<'a> {
    /// A glyph run and its baseline.
    Text(&'a TextItem, f64),
    /// An image and its placed size in points.
    Image { image: &'a Image, w: f64, h: f64 },
    Shape(&'a Shape),
}

impl<'a> Found<'a> {
    /// Every node it belongs to, innermost first.
    pub fn nodes(&self, s: &'a Session) -> impl Iterator<Item = &'a NodeRange> + use<'a> {
        let at = s.world().locate_span(self.span).and_then(|loc| Some((s.program().map_for(loc.file)?, loc.offset)));
        at.into_iter().flat_map(|(map, offset)| map.nodes_at(offset))
    }

    /// The innermost node that made it, and the innermost placed element it belongs to.
    pub fn node_and_element(&self, s: &'a Session) -> (Option<&'a NodeRange>, Option<&'a NodeRange>) {
        let mut nodes = self.nodes(s);
        let node = nodes.next();
        (node, node.filter(|n| n.placed).or_else(|| nodes.find(|n| n.placed)))
    }

    /// An image's size in pixels (none for a vector image).
    pub fn pixels(&self, s: &Session) -> Option<(u32, u32)> {
        let What::Image { image, .. } = self.what else { return None };
        match image.kind() {
            typst::visualize::ImageKind::Raster(r) => Some((r.width(), r.height())),
            _ => crate::lazy_images::lookup(image, &s.program().extras.lazy_images).map(|spec| (spec.width, spec.height)),
        }
    }

    fn item(&self, s: &'a Session, page: usize, include_ancestors: bool) -> Item {
        let name = |n: &NodeRange| (n.id.clone(), n.kind);
        let (node, element, ancestors) = if include_ancestors {
            let nodes: Vec<&NodeRange> = self.nodes(s).collect();
            (nodes.first().map(|n| name(n)), nodes.iter().find(|n| n.placed).map(|n| name(n)), nodes.into_iter().map(name).collect())
        } else {
            let (node, element) = self.node_and_element(s);
            (node.map(name), element.map(name), Vec::new())
        };
        let kind = match self.what {
            What::Text(text, baseline) => Kind::Text {
                text: text.text.to_string(),
                family: text.font.info().family.clone(),
                size: text.size.to_pt(),
                missing: lacks_glyph(text),
                baseline,
                fill: text.fill.clone(),
            },
            What::Image { image, w, h } => Kind::Image { px: self.pixels(s), w, h, image: image.clone() },
            What::Shape(shape) => Kind::Shape { paints: paints(shape).cloned().collect() },
        };
        Item { page, rect: self.rect, kind, span: self.span, node, element, ancestors }
    }
}

/// Whether the font has no glyph for some of a run's text (`.notdef`).
pub(crate) fn lacks_glyph(text: &TextItem) -> bool {
    text.glyphs.iter().any(|g| g.id == 0)
}

/// The paints a shape is drawn with (fill, stroke).
pub(crate) fn paints(shape: &Shape) -> impl Iterator<Item = &typst::visualize::Paint> {
    shape.fill.iter().chain(shape.stroke.iter().map(|s| &s.paint))
}

/// Everything drawn on a page (1-based), in the order it is drawn; nothing
/// for a page past the end.
pub(crate) fn visit<'a>(s: &'a Session, page: usize, f: &mut dyn FnMut(Found<'a>)) {
    if let Some(p) = page.checked_sub(1).and_then(|i| s.laid_out().get(i)) {
        walk(&p.frame, Transform::identity(), None, f);
    }
}

/// The extent on a page of what belongs to a node, if anything does.
pub(crate) fn rect_of(s: &Session, page: usize, id: &str) -> Option<Rect> {
    let mut out: Option<Rect> = None;
    visit(s, page, &mut |f| {
        if f.nodes(s).any(|n| n.id == id) {
            out = Some(out.map_or(f.rect, |r| r.union(f.rect)));
        }
    });
    out
}

/// Whether anything in the generated program belongs to a node of this id:
/// if not, nothing on any page does.
pub(crate) fn is_drawn(s: &Session, id: &str) -> bool {
    s.program().maps().any(|(_, m)| m.nodes().iter().any(|n| n.id == id))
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

    /// To hundredths of a point.
    fn rounded(self) -> Rect {
        Rect { x0: r2(self.x0), y0: r2(self.y0), x1: r2(self.x1), y1: r2(self.y1) }
    }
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

/// What a frame draws, in page coordinates; a group that clips (a cropped
/// picture, a clipped frame) cuts what is inside it to its own bounds.
fn walk<'a>(frame: &'a Frame, ts: Transform, clip: Option<Rect>, f: &mut dyn FnMut(Found<'a>)) {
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
                walk(&group.frame, ts, clip, f);
            }
            FrameItem::Text(text) => {
                let width = text.glyphs.iter().map(|g| g.x_advance.at(text.size)).sum::<typst::layout::Abs>();
                let size = text.size;
                let metrics = text.font.metrics();
                let top = Point::new(pos.x, pos.y - metrics.ascender.at(size));
                let Some(rect) = cut(corners(top, Size::new(width, metrics.ascender.at(size) - metrics.descender.at(size)), ts), clip) else { continue };
                let span = text.glyphs.first().map(|g| g.span.0).unwrap_or(Span::detached());
                f(Found { rect, what: What::Text(text, Point::new(pos.x, pos.y).transform(ts).y.to_pt()), span });
            }
            FrameItem::Image(image, size, span) => {
                let drawn = corners(*pos, *size, ts);
                // The placed size, after any scaling of the groups above it (all of it, cropped or not).
                let (w, h) = (drawn.x1 - drawn.x0, drawn.y1 - drawn.y0);
                let (w, h) = if is_rotated(ts) { (size.x.to_pt() * scale_of(ts), size.y.to_pt() * scale_of(ts)) } else { (w, h) };
                let Some(rect) = cut(drawn, clip) else { continue };
                f(Found { rect, what: What::Image { image, w, h }, span: *span });
            }
            FrameItem::Shape(shape, span) => {
                let b = fast_shape_bbox(shape);
                let Some(rect) = cut(corners(*pos + b.min, Size::new(b.max.x - b.min.x, b.max.y - b.min.y), ts), clip) else { continue };
                f(Found { rect, what: What::Shape(shape), span: *span });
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
    let all = s.laid_out();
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
    for page in &mut pages {
        // Where each node is in the page's list.
        let mut at: HashMap<&str, usize> = HashMap::new();
        let mut nodes: Vec<&NodeRange> = Vec::new();
        visit(s, page.page, &mut |f| {
            nodes.clear();
            nodes.extend(f.nodes(s));
            // Outermost first, so frames come before what is in them.
            for n in nodes.iter().rev() {
                match at.entry(&n.id) {
                    Entry::Occupied(e) => {
                        let placed = &mut page.nodes[*e.get()];
                        placed.rect = placed.rect.union(f.rect);
                    }
                    Entry::Vacant(e) => {
                        e.insert(page.nodes.len());
                        page.nodes.push(Placed { id: n.id.clone(), kind: n.kind, rect: f.rect });
                    }
                }
            }
        });
    }
    for p in &mut pages {
        for n in &mut p.nodes {
            n.rect = n.rect.rounded();
        }
    }
    pages
}

/// Whether a page has a picture on it, or words over a hundredth of it, by what `report` says of it.
pub(crate) fn has_content(s: &Session, page: usize) -> bool {
    let Some(p) = page.checked_sub(1).and_then(|i| s.laid_out().get(i)) else { return false };
    let enough = 0.01 * (p.frame.width().to_pt() * p.frame.height().to_pt());
    // Each node's extent so far, which only grows: the first that is enough settles it.
    let mut found = false;
    let mut seen: HashMap<&str, (&'static str, Rect)> = HashMap::new();
    let mut nodes: Vec<&NodeRange> = Vec::new();
    visit(s, page, &mut |f| {
        if found {
            return;
        }
        nodes.clear();
        nodes.extend(f.nodes(s));
        for n in nodes.iter().rev() {
            let (kind, rect) = seen.entry(&n.id).and_modify(|(_, r)| *r = r.union(f.rect)).or_insert((n.kind, f.rect));
            found |= match *kind {
                "image" | "svg" => true,
                "p" | "h" | "text" => rect.rounded().area() >= enough,
                _ => false,
            };
        }
    });
    found
}

fn r2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}
