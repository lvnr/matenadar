//! Text drawn as outlines (lettering), font metrics for line boxes, and QR
//! codes: things the compiler makes itself as SVG.

use std::fmt::Write;
use std::hash::{Hash, Hasher};

use matenadar_model::units::{num, push_decimal};
use typst::foundations::Bytes;
use typst::text::Font;

use crate::world::{Fonts, virtual_name};

/// Vertical metrics of a font in em: ascender above the baseline,
/// descender below it (positive), as browsers read them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VMetrics {
    pub ascender: f64,
    pub descender: f64,
}

impl VMetrics {
    pub const DEFAULT: VMetrics = VMetrics { ascender: 0.9, descender: 0.25 };

    pub fn of(font: &Font) -> Self {
        match ttf_parser::Face::parse(font.data().as_slice(), font.index()) {
            Ok(face) => {
                let upem = face.units_per_em() as f64;
                VMetrics { ascender: face.ascender() as f64 / upem, descender: -(face.descender() as f64) / upem }
            }
            Err(_) => VMetrics::DEFAULT,
        }
    }
}

/// A CSS weight word or number as a number.
pub fn weight_number(v: &serde_json::Value) -> u16 {
    match v {
        serde_json::Value::Number(n) => n.as_f64().unwrap_or(400.0).clamp(1.0, 1000.0) as u16,
        serde_json::Value::String(s) => match s.as_str() {
            "thin" => 100,
            "extralight" => 200,
            "light" => 300,
            "medium" => 500,
            "semibold" => 600,
            "bold" => 700,
            "extrabold" => 800,
            "black" => 900,
            _ => 400,
        },
        _ => 400,
    }
}

/// The first family of `families` the fonts have, in the given variant.
pub fn pick(fonts: &Fonts, families: &[String], weight: u16, italic: bool) -> Option<Font> {
    families.iter().find_map(|f| fonts.select(f, weight, italic))
}

/// Lettering: the text shaped with the font's features and drawn as one
/// SVG path. The box is CSS's: from the ascender to the descender.
pub struct Lettered {
    pub svg: String,
    pub width_pt: f64,
    pub height_pt: f64,
    /// Where the drawing's top-left corner sits from the element's (text on
    /// a path reaches above and left of the path's own coordinates).
    pub offset: (f64, f64),
}

pub struct LetterSpec<'a> {
    pub text: &'a str,
    pub font: &'a Font,
    pub size_pt: f64,
    pub tracking_pt: f64,
    pub features: &'a [String],
    pub fill: &'a str,
    pub stroke: Option<(&'a str, f64)>,
    pub line_height: f64,
    /// 0 left, 0.5 centre, 1 right, within `width_pt` when given.
    pub align: f64,
    pub width_pt: Option<f64>,
    /// Variable-font axes (`wght`, `wdth`, `opsz`…); axes the font lacks are skipped.
    pub variations: Vec<([u8; 4], f32)>,
    /// An SVG path (in points) to set the text along.
    pub path: Option<&'a str>,
    /// How far along the path the text's start (or middle, or end) falls.
    pub start_pt: Option<f64>,
}

/// All of it shapes the drawing, so all of it counts.
impl Hash for LetterSpec<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let LetterSpec { text, font, size_pt, tracking_pt, features, fill, stroke, line_height, align, width_pt, variations, path, start_pt } = self;
        (text, font, features, fill, path).hash(state);
        [size_pt, tracking_pt, line_height, align].map(|v| v.to_bits()).hash(state);
        [width_pt, start_pt].map(|v| v.map(f64::to_bits)).hash(state);
        stroke.map(|(color, w)| (color, w.to_bits())).hash(state);
        variations.len().hash(state);
        for (tag, v) in variations {
            (tag, v.to_bits()).hash(state);
        }
    }
}

/// Lettering as a file, under the name of its contents.
#[derive(Clone)]
pub(crate) struct Drawing {
    pub file: String,
    pub svg: Bytes,
    pub width_pt: f64,
    pub height_pt: f64,
    pub offset: (f64, f64),
}

/// `letter` with its fading, remembered while it is in use: a page with
/// lettering is written again at every edit, seldom with other letters.
#[comemo::memoize]
pub(crate) fn drawing(spec: &LetterSpec, faded: Option<u64>) -> Result<Drawing, String> {
    let Lettered { svg, width_pt, height_pt, offset } = letter(spec)?;
    let svg = match faded {
        Some(opacity) => svg_group(&svg, &format!(r#"opacity="{}""#, num(f64::from_bits(opacity)))),
        None => svg,
    };
    Ok(Drawing { file: virtual_name("svg", svg.as_bytes()), svg: Bytes::new(svg.into_bytes()), width_pt, height_pt, offset })
}

pub fn letter(spec: &LetterSpec) -> Result<Lettered, String> {
    let data = spec.font.data();
    let mut face = rustybuzz::Face::from_slice(data.as_slice(), spec.font.index()).ok_or("the font can't be shaped")?;
    let axes: Vec<ttf_parser::Tag> = face.variation_axes().into_iter().map(|a| a.tag).collect();
    let variations: Vec<rustybuzz::Variation> = spec
        .variations
        .iter()
        .map(|(tag, value)| rustybuzz::Variation { tag: ttf_parser::Tag::from_bytes(tag), value: *value })
        .filter(|v| axes.contains(&v.tag))
        .collect();
    if !variations.is_empty() {
        face.set_variations(&variations);
    }
    let upem = face.units_per_em() as f64;
    let scale = spec.size_pt / upem;
    let m = VMetrics::of(spec.font);
    let line_box = (m.ascender + m.descender) * spec.size_pt;
    let advance_line = spec.line_height.max(m.ascender + m.descender) * spec.size_pt;
    let features: Vec<rustybuzz::Feature> = spec
        .features
        .iter()
        .filter_map(|f| {
            let f = if let Some(off) = f.strip_prefix('-') { format!("{off}=0") } else { f.clone() };
            f.parse().ok()
        })
        .collect();

    // Each line's glyphs: (id, pen x, x offset, y offset, advance), in points.
    let shape = |line: &str| {
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(line);
        buf.guess_segment_properties();
        let shaped = rustybuzz::shape(&face, &features, buf);
        let mut x = 0.0;
        let mut glyphs = Vec::new();
        let count = shaped.glyph_infos().len();
        for (i, (info, pos)) in shaped.glyph_infos().iter().zip(shaped.glyph_positions()).enumerate() {
            let adv = pos.x_advance as f64 * scale;
            glyphs.push((info.glyph_id as u16, x, pos.x_offset as f64 * scale, pos.y_offset as f64 * scale, adv));
            x += adv;
            if i + 1 < count {
                x += spec.tracking_pt;
            }
        }
        (glyphs, x)
    };

    let mut d = String::new();
    let mut bounds = Bounds::default();
    if let Some(path) = spec.path {
        let along = Polyline::from_svg(path)?;
        let (glyphs, line_w) = shape(&spec.text.replace('\n', " "));
        let at = spec.start_pt.unwrap_or(along.length * spec.align);
        let first = at - line_w * spec.align;
        for &(gid, x, gx, gy, adv) in &glyphs {
            // Each letter stands on the path at its middle, turned to the path.
            let ((px, py), angle) = along.at(first + x + adv / 2.0);
            let (sin, cos) = angle.sin_cos();
            let mut pen = Pen { d: &mut d, ox: px, oy: py, s: scale, u0: gx - adv / 2.0, v0: -gy, cos, sin, bounds: &mut bounds };
            face.outline_glyph(ttf_parser::GlyphId(gid), &mut pen);
        }
    } else {
        let mut lines = Vec::new();
        let mut widest: f64 = 0.0;
        for line in spec.text.split('\n') {
            let (glyphs, w) = shape(line);
            widest = widest.max(w);
            lines.push((glyphs, w));
        }
        let width = spec.width_pt.unwrap_or(widest);
        for (row, (glyphs, line_w)) in lines.iter().enumerate() {
            let baseline = m.ascender * spec.size_pt + advance_line * row as f64;
            let dx = (width - line_w) * spec.align;
            for &(gid, x, gx, gy, _) in glyphs {
                let mut pen = Pen { d: &mut d, ox: dx + x + gx, oy: baseline - gy, s: scale, u0: 0.0, v0: 0.0, cos: 1.0, sin: 0.0, bounds: &mut bounds };
                face.outline_glyph(ttf_parser::GlyphId(gid), &mut pen);
            }
        }
        let height = if lines.len() <= 1 { line_box } else { line_box + advance_line * (lines.len() - 1) as f64 };
        bounds = Bounds { x0: 0.0, y0: 0.0, x1: width, y1: height, any: true };
    }
    if !bounds.any {
        bounds = Bounds { x0: 0.0, y0: 0.0, x1: 0.0, y1: 0.0, any: true };
    }
    let stroke = match spec.stroke {
        Some((color, w)) => {
            // Room for the stroke outside the outlines.
            bounds.x0 -= w;
            bounds.y0 -= w;
            bounds.x1 += w;
            bounds.y1 += w;
            format!(r#" stroke="{color}" stroke-width="{w}""#)
        }
        None => String::new(),
    };
    let (w, h) = (bounds.x1 - bounds.x0, bounds.y1 - bounds.y0);
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}pt" height="{h}pt" viewBox="{x} {y} {w} {h}"><path fill="{fill}"{stroke} d="{d}"/></svg>"#,
        x = round(bounds.x0),
        y = round(bounds.y0),
        w = round(w),
        h = round(h),
        fill = spec.fill,
    );
    Ok(Lettered { svg, width_pt: w, height_pt: h, offset: (bounds.x0, bounds.y0) })
}

#[derive(Default)]
struct Bounds {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    any: bool,
}

impl Bounds {
    fn add(&mut self, x: f64, y: f64) {
        if self.any {
            self.x0 = self.x0.min(x);
            self.y0 = self.y0.min(y);
            self.x1 = self.x1.max(x);
            self.y1 = self.y1.max(y);
        } else {
            *self = Bounds { x0: x, y0: y, x1: x, y1: y, any: true };
        }
    }
}

/// The length of an SVG path's first subpath, in its own units.
pub fn path_length(d: &str) -> Option<f64> {
    Polyline::from_svg(d).ok().map(|p| p.length)
}

/// A path flattened to points, for finding where a distance along it lands.
struct Polyline {
    points: Vec<(f64, f64)>,
    /// Distance from the start to each point.
    dist: Vec<f64>,
    length: f64,
}

impl Polyline {
    fn from_svg(d: &str) -> Result<Self, String> {
        let path = kurbo::BezPath::from_svg(d).map_err(|e| format!("the path can't be read: {e}"))?;
        let mut points: Vec<(f64, f64)> = Vec::new();
        let mut first = None;
        kurbo::flatten(&path, 0.02, |el| match el {
            // Text follows the first subpath only.
            kurbo::PathEl::MoveTo(p) if points.is_empty() => {
                points.push((p.x, p.y));
                first = Some((p.x, p.y));
            }
            kurbo::PathEl::LineTo(p) if first.is_some() => points.push((p.x, p.y)),
            kurbo::PathEl::ClosePath => {
                if let Some(f) = first.take() {
                    points.push(f);
                }
            }
            _ => {}
        });
        if points.len() < 2 {
            return Err("the path has no length".into());
        }
        let mut dist = vec![0.0];
        for w in points.windows(2) {
            let last = *dist.last().unwrap();
            dist.push(last + ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt());
        }
        let length = *dist.last().unwrap();
        Ok(Polyline { points, dist, length })
    }

    /// The point `s` along the path and the path's direction there (radians).
    /// Beyond the ends, the path continues straight.
    fn at(&self, s: f64) -> ((f64, f64), f64) {
        let i = self.dist.partition_point(|&d| d <= s).clamp(1, self.points.len() - 1);
        let (a, b) = (self.points[i - 1], self.points[i]);
        let seg = self.dist[i] - self.dist[i - 1];
        let t = if seg > 0.0 { (s - self.dist[i - 1]) / seg } else { 0.0 };
        ((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t), (b.1 - a.1).atan2(b.0 - a.0))
    }
}

/// Writes glyph outlines as SVG path data: font units scaled by `s`, offset
/// by (`u0`, `v0`) from the glyph's origin, turned by the angle whose cosine
/// and sine are given, and placed at (`ox`, `oy`).
struct Pen<'a> {
    d: &'a mut String,
    ox: f64,
    oy: f64,
    s: f64,
    u0: f64,
    v0: f64,
    cos: f64,
    sin: f64,
    bounds: &'a mut Bounds,
}

impl Pen<'_> {
    /// Writes a step of the path: its letter and its points.
    fn step<const N: usize>(&mut self, letter: char, points: [(f32, f32); N]) {
        let mut before = letter;
        for (x, y) in points {
            let u = self.u0 + x as f64 * self.s;
            let v = self.v0 - y as f64 * self.s;
            let (px, py) = (self.ox + u * self.cos - v * self.sin, self.oy + u * self.sin + v * self.cos);
            self.bounds.add(px, py);
            self.d.push(before);
            push_rounded(self.d, px);
            self.d.push(' ');
            push_rounded(self.d, py);
            before = ' ';
        }
    }
}

impl ttf_parser::OutlineBuilder for Pen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.step('M', [(x, y)]);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.step('L', [(x, y)]);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.step('Q', [(x1, y1), (x, y)]);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.step('C', [(x1, y1), (x2, y2), (x, y)]);
    }
    fn close(&mut self) {
        self.d.push('Z');
    }
}

/// Converts a `kurbo::BezPath` (in points) into a `typst::visualize::Curve`,
/// elevating quadratic Beziers cleanly to cubics.
pub fn bezpath_to_curve(path: &kurbo::BezPath) -> typst::visualize::Curve {
    use typst::layout::{Abs, Point};
    use typst::visualize::Curve;

    let pt = |p: kurbo::Point| Point::new(Abs::pt(p.x), Abs::pt(p.y));
    let mut curve = Curve::new();
    let mut last = kurbo::Point::ZERO;
    let mut start = kurbo::Point::ZERO;
    for el in path.elements() {
        match *el {
            kurbo::PathEl::MoveTo(p) => {
                curve.move_(pt(p));
                last = p;
                start = p;
            }
            kurbo::PathEl::LineTo(p) => {
                curve.line(pt(p));
                last = p;
            }
            kurbo::PathEl::QuadTo(c, p) => {
                let c1 = last + (c - last) * (2.0 / 3.0);
                let c2 = p + (c - p) * (2.0 / 3.0);
                curve.cubic(pt(c1), pt(c2), pt(p));
                last = p;
            }
            kurbo::PathEl::CurveTo(c1, c2, p) => {
                curve.cubic(pt(c1), pt(c2), pt(p));
                last = p;
            }
            kurbo::PathEl::ClosePath => {
                curve.close();
                last = start;
            }
        }
    }
    curve
}

/// Parses SVG path data `d` and optionally maps coordinates from `viewbox`
/// (`[vx, vy, vw, vh]`) into `[0..w_pt, 0..h_pt]` as a `typst::visualize::Curve`.
pub fn scaled_clip_curve(
    d: &str,
    viewbox: Option<[f64; 4]>,
    w_pt: f64,
    h_pt: f64,
) -> Result<typst::visualize::Curve, String> {
    let mut path = kurbo::BezPath::from_svg(d)
        .map_err(|e| format!("the clip path can't be read: {e}"))?;
    if let Some([vx, vy, vw, vh]) = viewbox
        && vw > 0.0
        && vh > 0.0
        && w_pt > 0.0
        && h_pt > 0.0
    {
        let sx = w_pt / vw;
        let sy = h_pt / vh;
        path.apply_affine(kurbo::Affine::new([sx, 0.0, 0.0, sy, -vx * sx, -vy * sy]));
    }
    Ok(bezpath_to_curve(&path))
}

/// Shapes `spec.text` (supporting multi-line `\n`, OpenType `features`,
/// variable-font `variations`, `tracking_pt`, `line_height`, horizontal `align`
/// within `spec.width_pt`, and vertical `valign` within `box_h_pt`) and
/// outlines every glyph directly into a `typst::visualize::Curve` for
/// infinite-DPI vector text-as-mask clipping.
pub fn text_clip_curve(
    spec: &LetterSpec,
    valign: f64,
    box_h_pt: Option<f64>,
) -> Result<typst::visualize::Curve, String> {
    let data = spec.font.data();
    let mut face = rustybuzz::Face::from_slice(data.as_slice(), spec.font.index())
        .ok_or("the font can't be shaped")?;
    let axes: Vec<ttf_parser::Tag> = face.variation_axes().into_iter().map(|a| a.tag).collect();
    let variations: Vec<rustybuzz::Variation> = spec
        .variations
        .iter()
        .map(|(tag, value)| rustybuzz::Variation { tag: ttf_parser::Tag::from_bytes(tag), value: *value })
        .filter(|v| axes.contains(&v.tag))
        .collect();
    if !variations.is_empty() {
        face.set_variations(&variations);
    }
    let upem = face.units_per_em() as f64;
    if upem <= 0.0 {
        return Err("the font has invalid units-per-em".into());
    }
    let scale = spec.size_pt / upem;
    let m = VMetrics::of(spec.font);
    let line_box = (m.ascender + m.descender) * spec.size_pt;
    let advance_line = spec.line_height.max(m.ascender + m.descender) * spec.size_pt;
    let features: Vec<rustybuzz::Feature> = spec
        .features
        .iter()
        .filter_map(|f| {
            let f = if let Some(off) = f.strip_prefix('-') { format!("{off}=0") } else { f.clone() };
            f.parse().ok()
        })
        .collect();

    let shape = |line: &str| {
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(line);
        buf.guess_segment_properties();
        let shaped = rustybuzz::shape(&face, &features, buf);
        let mut x = 0.0;
        let mut glyphs = Vec::new();
        let count = shaped.glyph_infos().len();
        for (i, (info, pos)) in shaped.glyph_infos().iter().zip(shaped.glyph_positions()).enumerate() {
            let adv = pos.x_advance as f64 * scale;
            glyphs.push((
                info.glyph_id as u16,
                x,
                pos.x_offset as f64 * scale,
                pos.y_offset as f64 * scale,
                adv,
            ));
            x += adv;
            if i + 1 < count {
                x += spec.tracking_pt;
            }
        }
        (glyphs, x)
    };

    let mut curve = typst::visualize::Curve::new();
    if let Some(path) = spec.path {
        let along = Polyline::from_svg(path)?;
        let (glyphs, line_w) = shape(&spec.text.replace('\n', " "));
        let at = spec.start_pt.unwrap_or(along.length * spec.align);
        let first = at - line_w * spec.align;
        for &(gid, x, gx, gy, adv) in &glyphs {
            let ((px, py), angle) = along.at(first + x + adv / 2.0);
            let (sin, cos) = angle.sin_cos();
            let mut pen = CurvePen {
                curve: &mut curve,
                ox: px,
                oy: py,
                s: scale,
                u0: gx - adv / 2.0,
                v0: -gy,
                cos,
                sin,
                last: (0.0, 0.0),
                start: (0.0, 0.0),
            };
            face.outline_glyph(ttf_parser::GlyphId(gid), &mut pen);
        }
    } else {
        let mut lines = Vec::new();
        let mut widest: f64 = 0.0;
        for line in spec.text.split('\n') {
            let (glyphs, w) = shape(line);
            widest = widest.max(w);
            lines.push((glyphs, w));
        }
        let width = spec.width_pt.unwrap_or(widest);
        let total_h = if lines.len() <= 1 {
            line_box
        } else {
            line_box + advance_line * (lines.len() - 1) as f64
        };
        let dy = box_h_pt.map(|bh| (bh - total_h) * valign.clamp(0.0, 1.0)).unwrap_or(0.0);
        for (row, (glyphs, line_w)) in lines.iter().enumerate() {
            let baseline = dy + m.ascender * spec.size_pt + advance_line * row as f64;
            let dx = (width - line_w) * spec.align;
            for &(gid, x, gx, gy, _) in glyphs {
                let mut pen = CurvePen {
                    curve: &mut curve,
                    ox: dx + x + gx,
                    oy: baseline - gy,
                    s: scale,
                    u0: 0.0,
                    v0: 0.0,
                    cos: 1.0,
                    sin: 0.0,
                    last: (0.0, 0.0),
                    start: (0.0, 0.0),
                };
                face.outline_glyph(ttf_parser::GlyphId(gid), &mut pen);
            }
        }
    }
    Ok(curve)
}

struct CurvePen<'a> {
    curve: &'a mut typst::visualize::Curve,
    ox: f64,
    oy: f64,
    s: f64,
    u0: f64,
    v0: f64,
    cos: f64,
    sin: f64,
    last: (f64, f64),
    start: (f64, f64),
}

impl CurvePen<'_> {
    #[inline]
    fn p(&self, x: f64, y: f64) -> typst::layout::Point {
        let u = self.u0 + x * self.s;
        let v = self.v0 - y * self.s;
        let px = self.ox + u * self.cos - v * self.sin;
        let py = self.oy + u * self.sin + v * self.cos;
        typst::layout::Point::new(typst::layout::Abs::pt(px), typst::layout::Abs::pt(py))
    }
}

impl ttf_parser::OutlineBuilder for CurvePen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        let (x, y) = (x as f64, y as f64);
        let p = self.p(x, y);
        self.curve.move_(p);
        self.last = (x, y);
        self.start = (x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let (x, y) = (x as f64, y as f64);
        let p = self.p(x, y);
        self.curve.line(p);
        self.last = (x, y);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (x0, y0) = self.last;
        let (x1, y1, x, y) = (x1 as f64, y1 as f64, x as f64, y as f64);
        let c1 = self.p(x0 + (2.0 / 3.0) * (x1 - x0), y0 + (2.0 / 3.0) * (y1 - y0));
        let c2 = self.p(x + (2.0 / 3.0) * (x1 - x), y + (2.0 / 3.0) * (y1 - y));
        let p = self.p(x, y);
        self.curve.cubic(c1, c2, p);
        self.last = (x, y);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let c1 = self.p(x1 as f64, y1 as f64);
        let c2 = self.p(x2 as f64, y2 as f64);
        let p = self.p(x as f64, y as f64);
        self.curve.cubic(c1, c2, p);
        self.last = (x as f64, y as f64);
    }
    fn close(&mut self) {
        self.curve.close();
        self.last = self.start;
    }
}

/// An SVG with everything inside its root wrapped in a group carrying `attrs`
/// (`opacity="0.5"`, `fill="#333"`).
pub fn svg_group(svg: &str, attrs: &str) -> String {
    let Some(open) = svg.find("<svg") else { return svg.to_string() };
    let Some(tag_end) = svg[open..].find('>').map(|i| open + i + 1) else { return svg.to_string() };
    if svg[..tag_end].ends_with("/>") {
        return svg.to_string();
    }
    let Some(close) = svg.rfind("</svg>") else { return svg.to_string() };
    format!("{}<g {attrs}>{}</g>{}", &svg[..tag_end], &svg[tag_end..close], &svg[close..])
}

/// An SVG with every colour mixed towards `toward` (`#rrggbb`) by `amount`:
/// hex colours, the names black and white, and the default black fill.
pub fn tint_svg(svg: &str, toward: &str, amount: f64) -> String {
    let target = parse_hex(toward.trim_start_matches('#')).unwrap_or((255, 255, 255));
    let a = amount.clamp(0.0, 1.0);
    let mix = |(r, g, b): (u8, u8, u8)| {
        let m = |c: u8, t: u8| (c as f64 + (t as f64 - c as f64) * a).round().clamp(0.0, 255.0) as u8;
        format!("#{:02x}{:02x}{:02x}", m(r, target.0), m(g, target.1), m(b, target.2))
    };
    let mut svg = svg.to_string();
    for (name, rgb) in [("black", (0u8, 0u8, 0u8)), ("white", (255, 255, 255))] {
        for (before, after) in [("=\"", "\""), ("='", "'"), (":", ";"), (": ", ";")] {
            svg = svg.replace(&format!("{before}{name}{after}"), &format!("{before}{}{after}", mix(rgb)));
        }
    }
    let bytes = svg.as_bytes();
    let mut out = String::with_capacity(svg.len());
    let mut i = 0;
    while i < svg.len() {
        if bytes[i] == b'#' {
            let before = &svg[..i];
            let in_ref = before.ends_with("url(") || before.ends_with("href=\"") || before.ends_with("href='");
            let len = svg[i + 1..].bytes().take_while(|b| b.is_ascii_hexdigit()).count();
            let next = svg.as_bytes().get(i + 1 + len).copied().unwrap_or(b' ');
            if !in_ref && (len == 3 || len == 6) && !next.is_ascii_alphanumeric() && next != b'-' && next != b'_' {
                if let Some(rgb) = parse_hex(&svg[i + 1..i + 1 + len]) {
                    out.push_str(&mix(rgb));
                    i += 1 + len;
                    continue;
                }
            }
        }
        let ch = svg[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    // Shapes with no fill are black.
    svg_group(&out, &format!(r#"fill="{}""#, mix((0, 0, 0))))
}

fn parse_hex(h: &str) -> Option<(u8, u8, u8)> {
    let v = |s: &str| u8::from_str_radix(s, 16).ok();
    match h.len() {
        3 => {
            let c: Vec<String> = h.chars().map(|c| format!("{c}{c}")).collect();
            Some((v(&c[0])?, v(&c[1])?, v(&c[2])?))
        }
        6 => Some((v(&h[0..2])?, v(&h[2..4])?, v(&h[4..6])?)),
        _ => None,
    }
}

fn round(v: f64) -> String {
    let mut out = String::new();
    push_rounded(&mut out, v);
    out
}

/// Writes a number to three decimals.
fn push_rounded(out: &mut String, v: f64) {
    let steps = (v * 1000.0).round();
    if steps.abs() < 1e15 {
        push_decimal(out, steps as i64, 3);
    } else {
        let _ = write!(out, "{}", steps / 1000.0);
    }
}

/// Basic raster image metadata parsed directly from file headers without pixel decoding.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageInfo {
    pub width: u32,
    pub height: u32,
    pub dpi: Option<f64>,
    pub format: typst::visualize::ExchangeFormat,
}

/// The pixel size of a PNG, JPEG, GIF or WebP file, from its header (respecting EXIF orientation).
pub fn image_size(data: &[u8]) -> Option<(u32, u32)> {
    image_info(data).map(|i| (i.width, i.height))
}

/// Parses dimensions, DPI, and format from PNG, JPEG, GIF, or WebP headers without decoding pixels.
pub fn image_info(data: &[u8]) -> Option<ImageInfo> {
    use typst::visualize::ExchangeFormat;
    let be16 = |b: &[u8]| u16::from_be_bytes([b[0], b[1]]) as u32;
    let be32 = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]);

    // PNG
    if data.starts_with(b"\x89PNG\r\n\x1a\n") && data.len() >= 33 && &data[12..16] == b"IHDR" {
        let w = be32(&data[16..20]);
        let h = be32(&data[20..24]);
        if w == 0 || h == 0 {
            return None;
        }
        let dpi = png_dpi(data);
        return Some(ImageInfo { width: w, height: h, dpi, format: ExchangeFormat::Png });
    }

    // GIF
    if (data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")) && data.len() >= 10 {
        let w = u16::from_le_bytes([data[6], data[7]]) as u32;
        let h = u16::from_le_bytes([data[8], data[9]]) as u32;
        if w == 0 || h == 0 {
            return None;
        }
        return Some(ImageInfo { width: w, height: h, dpi: None, format: ExchangeFormat::Gif });
    }

    // WebP (VP8X, VP8 , VP8L)
    if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") && data.len() >= 30 {
        let chunk = &data[12..16];
        let dims = if chunk == b"VP8X" {
            let w = 1 + (data[24] as u32 | ((data[25] as u32) << 8) | ((data[26] as u32) << 16));
            let h = 1 + (data[27] as u32 | ((data[28] as u32) << 8) | ((data[29] as u32) << 16));
            Some((w, h))
        } else if chunk == b"VP8 " && data.len() >= 30 && data[23..26] == [0x9d, 0x01, 0x2a] {
            let w = (u16::from_le_bytes([data[26], data[27]]) & 0x3fff) as u32;
            let h = (u16::from_le_bytes([data[28], data[29]]) & 0x3fff) as u32;
            Some((w, h))
        } else if chunk == b"VP8L" && data.len() >= 25 && data[20] == 0x2f {
            let bits = u32::from_le_bytes([data[21], data[22], data[23], data[24]]);
            let w = (bits & 0x3fff) + 1;
            let h = ((bits >> 14) & 0x3fff) + 1;
            Some((w, h))
        } else {
            None
        };
        if let Some((w, h)) = dims
            && w > 0
            && h > 0
        {
            return Some(ImageInfo { width: w, height: h, dpi: None, format: ExchangeFormat::Webp });
        }
        return None;
    }

    // JPEG (scan markers for SOF, APP0 JFIF DPI, APP1 EXIF orientation & DPI)
    if data.starts_with(&[0xFF, 0xD8]) {
        let mut i = 2;
        let mut dims: Option<(u32, u32)> = None;
        let mut jfif_dpi: Option<f64> = None;
        let mut exif_dpi: Option<f64> = None;
        let mut swap_wh = false;
        while i + 4 <= data.len() {
            if data[i] != 0xFF {
                i += 1;
                continue;
            }
            while i < data.len() && data[i] == 0xFF {
                i += 1;
            }
            if i >= data.len() {
                break;
            }
            let marker = data[i];
            i += 1;
            // Standalone markers without length
            if marker == 0xD9 || marker == 0xDA {
                // EOI or SOS (image scan begins)
                break;
            }
            if matches!(marker, 0x00 | 0x01 | 0xD0..=0xD8) {
                continue;
            }
            if i + 2 > data.len() {
                break;
            }
            let len = be16(&data[i..i + 2]) as usize;
            if len < 2 || i + len > data.len() {
                break;
            }
            let body = &data[i + 2..i + len];
            match marker {
                0xE0 if body.len() >= 12 && body.starts_with(b"JFIF\0") => {
                    let units = body[7];
                    let xd = be16(&body[8..10]) as f64;
                    let yd = be16(&body[10..12]) as f64;
                    let d = xd.max(yd);
                    if d > 0.0 {
                        if units == 1 {
                            jfif_dpi = Some(d);
                        } else if units == 2 {
                            jfif_dpi = Some(d * 2.54);
                        }
                    }
                }
                0xE1 if body.len() >= 14 && body.starts_with(b"Exif\0\0") => {
                    if let Some((ori, dpi)) = parse_exif_basic(&body[6..]) {
                        if matches!(ori, Some(5..=8)) {
                            swap_wh = true;
                        }
                        if dpi.is_some() {
                            exif_dpi = dpi;
                        }
                    }
                }
                0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF if body.len() >= 5 => {
                    let h = be16(&body[1..3]);
                    let w = be16(&body[3..5]);
                    if w > 0 && h > 0 {
                        dims = Some((w, h));
                    }
                }
                _ => {}
            }
            i += len;
        }
        if let Some((w, h)) = dims {
            let (width, height) = if swap_wh { (h, w) } else { (w, h) };
            let dpi = exif_dpi.or(jfif_dpi).filter(|d| d.is_finite() && *d > 0.0);
            return Some(ImageInfo { width, height, dpi, format: ExchangeFormat::Jpg });
        }
    }
    None
}

fn png_dpi(data: &[u8]) -> Option<f64> {
    let mut i = 8;
    while i + 12 <= data.len() {
        let len = u32::from_be_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]) as usize;
        let kind = &data[i + 4..i + 8];
        if kind == b"IDAT" || kind == b"IEND" {
            break;
        }
        if kind == b"pHYs" && len == 9 && i + 8 + 9 <= data.len() {
            let b = &data[i + 8..i + 17];
            if b[8] == 1 {
                let x = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f64;
                let y = u32::from_be_bytes([b[4], b[5], b[6], b[7]]) as f64;
                let d = x.max(y) * 0.0254;
                if d > 0.0 && d.is_finite() {
                    return Some(d);
                }
            }
            return None;
        }
        i = i.checked_add(12)?.checked_add(len)?;
    }
    None
}

/// Parses IFD0 orientation (tag 0x0112) and resolution DPI (0x011A/0x011B/0x0128) from TIFF bytes.
fn parse_exif_basic(tiff: &[u8]) -> Option<(Option<u16>, Option<f64>)> {
    if tiff.len() < 8 {
        return None;
    }
    let le = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |o: usize| -> Option<u16> {
        let b = tiff.get(o..o + 2)?;
        Some(if le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) })
    };
    let u32_at = |o: usize| -> Option<u32> {
        let b = tiff.get(o..o + 4)?;
        Some(if le { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) } else { u32::from_be_bytes([b[0], b[1], b[2], b[3]]) })
    };
    if u16_at(2)? != 42 {
        return None;
    }
    let ifd = u32_at(4)? as usize;
    let count = u16_at(ifd)? as usize;
    let mut orientation = None;
    let mut x_res: Option<f64> = None;
    let mut y_res: Option<f64> = None;
    let mut unit: u16 = 2; // EXIF default: inches
    for n in 0..count.min(128) {
        let off = ifd.checked_add(2)?.checked_add(n * 12)?;
        let tag = u16_at(off)?;
        let typ = u16_at(off + 2)?;
        let cnt = u32_at(off + 4)?;
        match tag {
            0x0112 if typ == 3 && cnt >= 1 => {
                orientation = u16_at(off + 8);
            }
            0x0128 if typ == 3 && cnt >= 1 => {
                if let Some(u) = u16_at(off + 8) {
                    unit = u;
                }
            }
            0x011A | 0x011B if typ == 5 && cnt >= 1 => {
                let val_off = u32_at(off + 8)? as usize;
                let num = u32_at(val_off)? as f64;
                let den = u32_at(val_off + 4)? as f64;
                if den > 0.0 && num > 0.0 {
                    let v = num / den;
                    if tag == 0x011A {
                        x_res = Some(v);
                    } else {
                        y_res = Some(v);
                    }
                }
            }
            _ => {}
        }
    }
    let dpi = match (x_res, y_res) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
    .and_then(|v| match unit {
        2 => Some(v),
        3 => Some(v * 2.54),
        _ => None,
    });
    Some((orientation, dpi))
}

/// One styled text run inside a hard-line for fast Rust-side balanced width calculation.
pub struct BalanceRun<'a> {
    pub text: String,
    pub font: &'a Font,
    pub size_pt: f64,
    pub tracking_pt: f64,
    pub features: Vec<String>,
    pub variations: Vec<([u8; 4], f32)>,
    /// Byte offsets in `text` of ASCII spaces that must NOT break (`wrap: pretty` / `~`).
    pub nbsp_offsets: Vec<usize>,
}

/// Computes the balanced paragraph width (narrowest width in `<= avail_w` that keeps
/// the same greedy line count as `avail_w`) directly via `rustybuzz`, matching
/// `mt-balanced` without invoking Typst's `layout()` + `measure()` loop.
/// Returns `None` if any character/font falls outside the fast LTR Latin path.
pub fn balanced_width(hard_lines: &[Vec<BalanceRun<'_>>], avail_w: f64) -> Option<f64> {
    if !avail_w.is_finite() || avail_w <= 1.0 {
        return None;
    }

    #[derive(Clone, Copy)]
    struct BreakUnit {
        width: f64,
        trailing_space: f64,
    }

    let mut parsed_lines: Vec<Vec<BreakUnit>> = Vec::with_capacity(hard_lines.len());
    let mut nat_w = 0.0f64;
    let mut max_unit_w = 0.0f64;

    for line_runs in hard_lines {
        let mut units: Vec<BreakUnit> = Vec::new();
        let mut expect_new_unit = true;

        for run in line_runs {
            if run.text.is_empty() {
                continue;
            }
            // Only handle simple LTR Latin + standard punctuation so complex scripts
            // (CJK, Arabic, Hebrew, Thai, Indic, combining marks, control chars) fall back to Typst.
            for ch in run.text.chars() {
                let ok = (ch >= ' ' && ch <= '\u{024F}' && ch != '\u{00AD}')
                    || ('\u{2010}'..='\u{2027}').contains(&ch)
                    || ('\u{2030}'..='\u{203A}').contains(&ch);
                if !ok {
                    return None;
                }
            }

            let data = run.font.data();
            let mut face = rustybuzz::Face::from_slice(data.as_slice(), run.font.index())?;
            if !run.variations.is_empty() {
                let axes: Vec<ttf_parser::Tag> = face.variation_axes().into_iter().map(|a| a.tag).collect();
                let vars: Vec<rustybuzz::Variation> = run
                    .variations
                    .iter()
                    .map(|(tag, value)| rustybuzz::Variation { tag: ttf_parser::Tag::from_bytes(tag), value: *value })
                    .filter(|v| axes.contains(&v.tag))
                    .collect();
                if !vars.is_empty() {
                    face.set_variations(&vars);
                }
            }
            // Bail to Typst if the font is missing any glyph (would trigger font fallback).
            for ch in run.text.chars() {
                if !ch.is_whitespace() && face.glyph_index(ch).is_none() {
                    return None;
                }
            }

            let upem = face.units_per_em() as f64;
            if upem <= 0.0 {
                return None;
            }
            let scale = run.size_pt / upem;
            let features: Vec<rustybuzz::Feature> = run
                .features
                .iter()
                .filter_map(|f| {
                    let f = if let Some(off) = f.strip_prefix('-') { format!("{off}=0") } else { f.clone() };
                    f.parse().ok()
                })
                .collect();

            // Replace non-breaking space U+00A0 with ASCII space for shaping (measuring space
            // advance even in fonts lacking a U+00A0 cmap entry) while tracking nbsp positions.
            let mut shape_text = String::with_capacity(run.text.len());
            let mut nbsp_pos = run.nbsp_offsets.clone();
            for (bidx, ch) in run.text.char_indices() {
                if ch == '\u{00A0}' {
                    nbsp_pos.push(shape_text.len());
                    shape_text.push(' ');
                } else {
                    if !nbsp_pos.is_empty() && shape_text.len() != bidx {
                        // Remap only needed if U+00A0 shifted byte offsets; bail to be safe.
                        return None;
                    }
                    shape_text.push(ch);
                }
            }

            let mut buf = rustybuzz::UnicodeBuffer::new();
            buf.push_str(&shape_text);
            buf.set_direction(rustybuzz::Direction::LeftToRight);
            buf.guess_segment_properties();
            let shaped = rustybuzz::shape(&face, &features, buf);
            let infos = shaped.glyph_infos();
            let positions = shaped.glyph_positions();

            // Walk shaped clusters (group glyphs sharing the same cluster byte offset).
            let mut gi = 0;
            while gi < infos.len() {
                let c_start = infos[gi].cluster as usize;
                let mut gj = gi + 1;
                while gj < infos.len() && infos[gj].cluster as usize == c_start {
                    gj += 1;
                }
                let c_end = if gj < infos.len() { infos[gj].cluster as usize } else { shape_text.len() };
                if c_end < c_start || c_end > shape_text.len() {
                    return None;
                }
                let mut cw = 0.0f64;
                for pos in &positions[gi..gj] {
                    cw += pos.x_advance as f64 * scale + run.tracking_pt;
                }
                let slice = &shape_text[c_start..c_end];
                if slice == " " && !nbsp_pos.contains(&c_start) {
                    if let Some(last) = units.last_mut() {
                        last.trailing_space += cw;
                    }
                    expect_new_unit = true;
                } else if slice.contains(' ') && !nbsp_pos.contains(&c_start) {
                    // Cluster spanning across a breakable space: bail to Typst.
                    return None;
                } else {
                    if expect_new_unit || units.is_empty() {
                        units.push(BreakUnit { width: cw, trailing_space: 0.0 });
                        expect_new_unit = false;
                    } else if let Some(last) = units.last_mut() {
                        last.width += cw;
                    }
                    // Break opportunity right after `-`, `–`, `—`, `/` when mid-word and
                    // not followed by whitespace or closing punctuation.
                    if matches!(slice, "-" | "–" | "—" | "/")
                        && units.last().is_some_and(|u| u.width > cw + 1e-6)
                    {
                        let next_ch = shape_text[c_end..].chars().next();
                        let allow_after = next_ch.is_some_and(|nc| {
                            !nc.is_whitespace()
                                && !matches!(nc, ')' | ']' | '}' | '"' | '\'' | '”' | '’' | '.' | ',' | ';' | ':' | '!' | '?' | '-' | '–' | '—')
                        });
                        if allow_after {
                            expect_new_unit = true;
                        }
                    }
                }
                gi = gj;
            }
        }

        // Compute natural unwrapped width of this hard-line (ignoring final trailing space).
        let mut line_nat = 0.0f64;
        for (i, u) in units.iter().enumerate() {
            max_unit_w = max_unit_w.max(u.width);
            line_nat += u.width;
            if i + 1 < units.len() {
                line_nat += u.trailing_space;
            }
        }
        nat_w = nat_w.max(line_nat);
        parsed_lines.push(units);
    }

    if nat_w <= 0.0 {
        return Some(0.2f64.min(avail_w));
    }
    if nat_w + 0.5 <= avail_w {
        return Some(avail_w.min(nat_w + 0.5));
    }

    let simulate = |cap: f64| -> (usize, f64) {
        let mut total_lines = 0usize;
        let mut widest = 0.0f64;
        for units in &parsed_lines {
            if units.is_empty() {
                total_lines += 1;
                continue;
            }
            let mut lines = 1usize;
            let mut line_w = 0.0f64;
            let mut pending_space = 0.0f64;
            for u in units {
                if line_w == 0.0 {
                    line_w = u.width;
                } else if line_w + pending_space + u.width <= cap + 1e-6 {
                    line_w += pending_space + u.width;
                } else {
                    widest = widest.max(line_w);
                    lines += 1;
                    line_w = u.width;
                }
                pending_space = u.trailing_space;
            }
            widest = widest.max(line_w);
            total_lines += lines;
        }
        (total_lines, widest)
    };

    let (full_lines, full_max_w) = simulate(avail_w);
    if full_lines <= parsed_lines.len() {
        return Some(avail_w.min(full_max_w + 0.75));
    }

    let mut hi = avail_w.min(full_max_w);
    let mut lo = (avail_w * 0.35).max(max_unit_w).min(hi);
    for _ in 0..14 {
        if hi - lo <= 0.5 {
            break;
        }
        let mid = (lo + hi) * 0.5;
        let (n, used) = simulate(mid);
        if n > full_lines {
            lo = mid;
        } else {
            hi = used.min(mid).max(lo);
        }
    }
    Some(avail_w.min(hi + 0.75))
}

/// The runs of a QR code as Typst writes a list of them, and the side in
/// modules, remembered while they are in use.
#[comemo::memoize]
pub(crate) fn qr_list(data: &str, ecc: &str, quiet: u32) -> Result<(std::sync::Arc<str>, u32), String> {
    let (runs, side) = qr_runs(data, ecc, quiet)?;
    let mut list = String::with_capacity(runs.len() * 10);
    for (i, (x, y, length)) in runs.iter().enumerate() {
        let _ = write!(list, "{}({x},{y},{length})", if i > 0 { "," } else { "" });
    }
    Ok((list.into(), side))
}

/// A QR code as SVG, one unit per module, dark modules merged per row.
/// A QR code as runs of dark modules, `(x, y, length)` in modules from the
/// top-left corner (quiet zone included), and the side in modules.
pub fn qr_runs(data: &str, ecc: &str, quiet: u32) -> Result<(Vec<(u32, u32, u32)>, u32), String> {
    use qrcode::{Color, EcLevel, QrCode};
    let level = match ecc {
        "L" => EcLevel::L,
        "Q" => EcLevel::Q,
        "H" => EcLevel::H,
        _ => EcLevel::M,
    };
    let code = QrCode::with_error_correction_level(data.as_bytes(), level).map_err(|e| format!("QR code: {e}"))?;
    let n = code.width() as u32;
    let mut runs = Vec::new();
    for y in 0..n {
        let mut x = 0;
        while x < n {
            if code[(x as usize, y as usize)] == Color::Dark {
                let start = x;
                while x < n && code[(x as usize, y as usize)] == Color::Dark {
                    x += 1;
                }
                runs.push((start + quiet, y + quiet, x - start));
            } else {
                x += 1;
            }
        }
    }
    Ok((runs, n + 2 * quiet))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_codes_decode_to_a_square_of_modules() {
        let (runs, size) = qr_runs("https://askaldus.com", "M", 0).unwrap();
        assert!(!runs.is_empty());
        assert_eq!(size, 25, "a short URL at level M fits version 2 (25 modules)");
    }

    #[test]
    fn weights_from_words_and_numbers() {
        assert_eq!(weight_number(&serde_json::json!("semibold")), 600);
        assert_eq!(weight_number(&serde_json::json!(350)), 350);
    }

    #[test]
    fn scaled_clip_curve_maps_viewbox_and_elevates_quadratics() {
        use typst::visualize::CurveItem;
        let curve = scaled_clip_curve(
            "M 10 20 Q 60 20 60 70 L 10 70 Z",
            Some([10.0, 20.0, 50.0, 50.0]),
            100.0,
            200.0,
        )
        .expect("scaled curve");
        assert!(matches!(curve.0[0], CurveItem::Move(p) if (p.x.to_pt()).abs() < 1e-6 && (p.y.to_pt()).abs() < 1e-6));
        assert!(matches!(curve.0[1], CurveItem::Cubic(_, _, p) if (p.x.to_pt() - 100.0).abs() < 1e-6 && (p.y.to_pt() - 200.0).abs() < 1e-6));
        assert!(matches!(curve.0[2], CurveItem::Line(p) if (p.x.to_pt()).abs() < 1e-6 && (p.y.to_pt() - 200.0).abs() < 1e-6));
        assert!(matches!(curve.0[3], CurveItem::Close));
    }

    #[cfg(feature = "embedded-fonts")]
    #[test]
    fn text_clip_curve_outlines_multiline_text_with_valign() {
        let fonts = Fonts::from_data(std::iter::empty());
        let font = fonts.select("Libertinus Serif", 400, false).expect("embedded font");
        let spec = LetterSpec {
            text: "HI\nLO",
            font: &font,
            size_pt: 24.0,
            tracking_pt: 1.0,
            features: &[],
            fill: "#000",
            stroke: None,
            line_height: 1.2,
            align: 0.5,
            width_pt: Some(120.0),
            variations: vec![],
            path: None,
            start_pt: None,
        };
        let top = text_clip_curve(&spec, 0.0, Some(200.0)).expect("top text clip");
        let bot = text_clip_curve(&spec, 1.0, Some(200.0)).expect("bottom text clip");
        assert!(!top.0.is_empty());
        assert_eq!(top.0.len(), bot.0.len());
        let first_y = |c: &typst::visualize::Curve| match c.0[0] {
            typst::visualize::CurveItem::Move(p) => p.y.to_pt(),
            _ => panic!("expected Move"),
        };
        assert!(first_y(&bot) > first_y(&top) + 100.0);
    }
}
