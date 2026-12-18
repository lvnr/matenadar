//! Elements: things placed at a position.

use matenadar_model::Length;
use matenadar_model::block::{Block, Inline, Para, Run, content_of};
use matenadar_model::element::{
    Clip, ClipSpec, ClipText, Element, GridCell, GridRow, ImageMask, LetterGrid, Lettering, Origin, Place, TextFrame,
};
use matenadar_model::style::{Gradient, Radius, Stroke, TextStyle};
use matenadar_model::units::num;

use super::Gen;
use super::typ::{anchor, insets, insets_pt, radius, str_lit, stroke_outset, when};
use crate::effects::Effect;
use crate::glyphs::{LetterSpec, letter, pick, qr_runs, svg_group, tint_svg, weight_number};

type FadedEntry = ((String, u64, u128), Vec<u8>, &'static str);
static FADED_CACHE: std::sync::OnceLock<std::sync::Mutex<Vec<FadedEntry>>> = std::sync::OnceLock::new();

pub(crate) fn clear_faded_cache() {
    if let Some(c) = FADED_CACHE.get()
        && let Ok(mut guard) = c.lock()
    {
        guard.clear();
        guard.shrink_to_fit();
    }
}

impl Gen<'_> {
    pub fn element(&mut self, e: &Element, scaled: bool) {
        let start = self.out.len();
        // Only an element placed on the page itself knows the page's safe zone.
        let geom = self.page_geom.take();
        if let Element::Line(l) = e {
            let p = |v: &Option<Length>| v.map(|l| l.typst()).unwrap_or_else(|| "0pt".into());
            let stroke = l.stroke.as_ref().map(|s| self.pal.stroke(s, scaled)).unwrap_or_else(|| "1pt".into());
            let body = format!(
                "place(top + left, line(start: ({}, {}), end: ({}, {}), stroke: {stroke}))",
                p(&l.x1),
                p(&l.y1),
                p(&l.x2),
                p(&l.y2)
            );
            self.wrap_when(l.when.as_deref(), &body);
            self.placed_node(l.id.as_deref(), "line", start);
            return;
        }
        let place = e.place().cloned().unwrap_or_default();
        let x = place.x.map(|v| v.typst()).unwrap_or_else(|| "0pt".into());
        let y = place.y.map(|v| v.typst()).unwrap_or_else(|| "0pt".into());
        let (fx, fy) = anchor(place.anchor.as_deref());
        let rot = place.rotate.unwrap_or(0.0);

        // Determine up-front whether this element needs the compositing layer
        // (blend mode, isolated group opacity, or backdrop blur). When it does,
        // inner drawings stay at opacity 1.0 and the outer `<mt-fx-*>` applies
        // opacity once to the whole isolated group (preventing double-fading).
        let blend = place.blend.filter(|b| !b.is_normal());
        let backdrop_blur_pt = place.backdrop_blur.and_then(|l| l.pt()).filter(|&v| v > 0.0);
        let local_op = place.opacity.unwrap_or(1.0);
        let auto_isolate = match e {
            Element::Group(g) => local_op < 1.0 && (g.children.len() > 1 || g.fill.is_some() || g.stroke.is_some()),
            Element::Path(p) => p.image.is_some() && local_op < 1.0,
            _ => false,
        };
        let isolate = place.isolate.unwrap_or(auto_isolate);
        let needs_comp = blend.is_some() || isolate || backdrop_blur_pt.is_some();
        let inherited_op = self.opacity;
        let effective_op = local_op * inherited_op;
        let inner_op = if needs_comp { 1.0 } else { effective_op };

        // The element's body as a Typst expression (code mode).
        let body = match e {
            Element::Text(t) => {
                if let Some(id) = place.id.as_deref().filter(|id| self.labels && super::label_safe(id)) {
                    self.raw(&format!("#place(top + left, dx: {x}, dy: {y}, [#metadata({}) <{id}>])\n", str_lit(id)));
                }
                self.text_frame(t, &place, &x, &y, fx, fy, rot, scaled, geom);
                self.placed_node(place.id.as_deref(), if place.decorative == Some(true) { "decorative" } else { "text" }, start);
                return;
            }
            Element::Image(i) => {
                let mut args = Vec::new();
                if let Some(w) = &place.w {
                    args.push(format!("width: {}", w.typst()));
                }
                if let Some(h) = &place.h {
                    args.push(format!("height: {}", h.typst()));
                }
                args.push(format!("fit: {}", str_lit(i.fit.as_deref().unwrap_or("cover"))));
                let asset = self.asset(&i.src);
                let resolved_mask = i.mask.as_ref().and_then(|m| self.resolve_image_mask(m, &place, asset.as_deref()));
                let shown = asset.as_ref().map(|p| self.picture_with_mask(p, i.filter.as_ref(), inner_op, resolved_mask));
                let focused = match (&asset, &shown, i.focus, place.w.and_then(|w| w.pt()), place.h.and_then(|h| h.pt())) {
                    (Some(orig), Some(p), Some((fx, fy)), Some(bw), Some(bh)) if i.fit.as_deref().unwrap_or("cover") == "cover" => {
                        self.assets.header_info(orig).map(|info| {
                            let (iw, ih) = (info.width, info.height);
                            let scale = (bw / iw as f64).max(bh / ih as f64);
                            let (sw, sh) = (iw as f64 * scale, ih as f64 * scale);
                            format!(
                                "box(width: {}pt, height: {}pt, clip: true, place(top + left, dx: {}pt, dy: {}pt, image({}, width: {}pt, height: {}pt)))",
                                num(bw),
                                num(bh),
                                num(-(sw - bw) * fx.clamp(0.0, 1.0)),
                                num(-(sh - bh) * fy.clamp(0.0, 1.0)),
                                str_lit(p),
                                num(sw),
                                num(sh)
                            )
                        })
                    }
                    _ => None,
                };
                let cropped = match (i.crop, &shown) {
                    (Some(c), Some(p)) => Some(crop_call(
                        p,
                        &c,
                        place.w.map(|w| w.typst()),
                        place.h.map(|h| h.typst()),
                        i.fit.as_deref().unwrap_or("cover"),
                        i.focus,
                    )),
                    _ => None,
                };
                let mut body = match (cropped, focused, shown) {
                    (Some(c), _, _) => c,
                    (None, Some(f), _) => f,
                    (None, None, Some(p)) => format!("image({}, {})", str_lit(&p), args.join(", ")),
                    (None, None, None) => format!(
                        "rect({}, fill: luma(88%), stroke: 0.5pt + red)",
                        args.iter().filter(|a| !a.starts_with("fit")).cloned().collect::<Vec<_>>().join(", ")
                    ),
                };
                match i.flip.as_deref() {
                    Some("x") | Some("horizontal") => body = format!("scale(x: -100%, reflow: false, {body})"),
                    Some("y") | Some("vertical") => body = format!("scale(y: -100%, reflow: false, {body})"),
                    Some("both") => body = format!("scale(x: -100%, y: -100%, reflow: false, {body})"),
                    _ => {}
                }
                if i.radius.is_some() || i.stroke.is_some() {
                    body = format!(
                        "box(clip: true{}{}, {body})",
                        i.radius.as_ref().map(|r| format!(", radius: {}", radius(r, scaled))).unwrap_or_default(),
                        i.stroke.as_ref().map(|s| format!(", stroke: {}", self.pal.border(s, scaled))).unwrap_or_default()
                    );
                }
                body
            }
            Element::Rect(s) | Element::Ellipse(s) => {
                let shape = if matches!(e, Element::Rect(_)) { "rect" } else { "ellipse" };
                let mut args = vec![
                    format!("width: {}", place.w.map(|w| w.typst()).unwrap_or_else(|| "0pt".into())),
                    format!("height: {}", place.h.map(|h| h.typst()).unwrap_or_else(|| "0pt".into())),
                ];
                args.push(format!("fill: {}", s.fill.as_ref().map(|f| self.pal.fill(f)).unwrap_or_else(|| "none".into())));
                args.push(format!("stroke: {}", s.stroke.as_ref().map(|b| self.pal.border(b, scaled)).unwrap_or_else(|| "none".into())));
                if let Some(o) = s.stroke.as_ref().and_then(|b| stroke_outset(b, place.stroke_align.as_deref(), scaled)) {
                    args.push(format!("outset: {o}"));
                }
                if let (Some(r), "rect") = (&s.radius, shape) {
                    args.push(format!("radius: {}", radius(r, scaled)));
                }
                format!("{shape}({})", args.join(", "))
            }
            Element::Path(p) => self.path_element(p, &place, scaled, inner_op),
            Element::Svg(s) => {
                let op = inner_op;
                let changed = s.viewbox.is_some() || s.tint.is_some() || op < 1.0;
                let path = if changed {
                    let text = match (&s.src, &s.markup) {
                        (Some(src), _) => self.asset(src).and_then(|p| String::from_utf8(self.assets.read(&p)?.to_vec()).ok()),
                        (None, Some(m)) => Some(m.clone()),
                        _ => None,
                    };
                    text.map(|mut t| {
                        if let Some(vb) = &s.viewbox {
                            t = with_viewbox(&t, vb);
                        }
                        if let Some(tint) = &s.tint {
                            t = tint_svg(&t, &self.pal.svg(&tint.color), tint.amount);
                        }
                        if op < 1.0 {
                            t = svg_group(&t, &format!(r#"opacity="{}""#, num(op)));
                        }
                        self.file("svg", t.into_bytes())
                    })
                } else {
                    match (&s.src, &s.markup) {
                        (Some(src), _) => self.asset(src),
                        (None, Some(m)) => Some(self.file("svg", m.clone().into_bytes())),
                        _ => None,
                    }
                };
                let mut args = Vec::new();
                if let Some(w) = &place.w {
                    args.push(format!("width: {}", w.typst()));
                }
                if let Some(h) = &place.h {
                    args.push(format!("height: {}", h.typst()));
                }
                args.push(format!("fit: {}", str_lit(s.fit.as_deref().unwrap_or("contain"))));
                match path {
                    Some(p) => format!("image({}, {})", str_lit(&p), args.join(", ")),
                    None => "none".into(),
                }
            }
            Element::Group(g) => {
                let mut args = Vec::new();
                if let Some(w) = &place.w {
                    args.push(format!("width: {}", w.typst()));
                }
                if let Some(h) = &place.h {
                    args.push(format!("height: {}", h.typst()));
                }
                if g.clip.as_ref().is_some_and(Clip::is_box) {
                    args.push("clip: true".into());
                }
                if let Some(f) = &g.fill {
                    args.push(format!("fill: {}", self.pal.fill(f)));
                }
                if let Some(s) = &g.stroke {
                    args.push(format!("stroke: {}", self.pal.border(s, scaled)));
                    if let Some(o) = stroke_outset(s, place.stroke_align.as_deref(), scaled) {
                        args.push(format!("outset: {o}"));
                    }
                }
                if let Some(r) = &g.radius {
                    args.push(format!("radius: {}", radius(r, scaled)));
                }
                // When isolated/composited, children stay at local opacity 1.0 and
                // the compositor fades the whole group once; otherwise propagate opacity.
                let outer = self.opacity;
                self.opacity = if needs_comp { 1.0 } else { outer * local_op };
                let inner = self.capture(|g2| {
                    for c in &g.children {
                        g2.element(c, scaled);
                    }
                });
                self.opacity = outer;
                let mut body = format!("box({})[{inner}]", args.join(", "));
                if let Some(s) = g.scale.filter(|s| *s != 1.0) {
                    body = format!("scale({}%, origin: top + left, reflow: false, {body})", num(s * 100.0));
                }
                body
            }
            Element::Use(u) => {
                let comp = self.doc.design.components.get(&u.component).cloned();
                match comp.map(|c| c.expand(&u.component, &u.props)) {
                    Some(Ok(x)) if self.depth < 8 => {
                        self.depth += 1;
                        let w = place.w.or(x.w).map(|w| format!("width: {}", w.typst())).unwrap_or_default();
                        let h = place.h.or(x.h).map(|h| format!(", height: {}", h.typst())).unwrap_or_default();
                        let outer = self.opacity;
                        self.opacity = if needs_comp { 1.0 } else { outer * local_op };
                        let inner = self.capture(|g2| {
                            if x.blocks.is_empty() {
                                for c in &x.elements {
                                    g2.element(c, scaled);
                                }
                            } else {
                                g2.flow(&x.blocks, "mt-base", scaled);
                            }
                        });
                        self.depth -= 1;
                        self.opacity = outer;
                        format!("box({w}{h})[{inner}]")
                    }
                    Some(Err(err)) => {
                        self.problem(err);
                        "none".into()
                    }
                    _ => {
                        self.problem(format!("component \"{}\" is missing or nested too deeply", u.component));
                        "none".into()
                    }
                }
            }
            Element::Qr(q) => {
                let dark = q.color.as_ref().map(|c| self.pal.color(c)).unwrap_or_else(|| "black".into());
                let light = q.background.as_ref().map(|c| self.pal.color(c)).unwrap_or_else(|| "none".into());
                match qr_runs(&q.data, q.ecc.as_deref().unwrap_or("M"), q.quiet.unwrap_or(0)) {
                    Ok((runs, n)) => {
                        // Drawn as one vector shape, so every renderer keeps the modules square.
                        let w = place.w.map(|w| w.typst()).unwrap_or_else(|| "1in".into());
                        let runs: Vec<String> = runs.iter().map(|(x, y, l)| format!("({x},{y},{l})")).collect();
                        format!("mt-qr({w}, {n}, ({},), {dark}, {light})", runs.join(","))
                    }
                    Err(err) => {
                        self.problem(err);
                        "none".into()
                    }
                }
            }
            Element::Lettering(l) => self.lettering(l, &place, inner_op),
            Element::LetterGrid(g) => self.letter_grid(g, &place, scaled),
            Element::Ruling(r) => self.ruling(r, &place),
            Element::Calendar(c) => self.calendar(c, &place),
            Element::Panels(p) => self.panels(p, &place),
            Element::Balloon(b) => self.balloon(b, &place),
            Element::Barcode(bc) => {
                let w = place.w.and_then(|l| l.pt()).unwrap_or(160.0);
                let h = place.h.and_then(|l| l.pt()).unwrap_or(56.0);
                self.barcode_body(&bc.spec, w, h)
            }
            Element::Chart(ch) => {
                let w = place.w.and_then(|l| l.pt()).unwrap_or(280.0);
                let h = place.h.and_then(|l| l.pt()).unwrap_or(160.0);
                self.chart_body(&ch.spec, w, h)
            }
            Element::Line(_) => unreachable!(),
        };
        let mut body = body;
        // Text and shapes fade, and decorative text becomes outlines, after
        // layout; drawings fade themselves unless handled by the compositing layer.
        let decorative = place.decorative == Some(true);
        let drawing = matches!(e, Element::Svg(_) | Element::Lettering(_) | Element::Image(_))
            || matches!(e, Element::Path(p) if p.image.is_some());
        let clip_ref = match e {
            Element::Group(g) => g.clip.as_ref(),
            Element::Image(i) => i.clip.as_ref(),
            Element::Rect(s) | Element::Ellipse(s) => s.clip.as_ref(),
            _ => None,
        };
        let clip = clip_ref.and_then(|c| self.resolve_clip(c, &place));
        let backdrop_clip = backdrop_blur_pt.and_then(|_| self.backdrop_clip_for(e, &place, clip.as_ref()));
        let non_comp_op = local_op as f32;
        if needs_comp || (!drawing && (non_comp_op < 1.0 || decorative)) || clip.is_some() {
            let mut effect = if needs_comp {
                Effect {
                    opacity: (effective_op as f32).clamp(0.0, 1.0),
                    outline: decorative,
                    clip,
                    blend,
                    isolate,
                    backdrop_blur_pt,
                    backdrop_clip,
                }
            } else if drawing {
                let mut ef = Effect::new(1.0, false);
                ef.clip = clip;
                ef
            } else {
                let mut ef = Effect::new(non_comp_op, decorative);
                ef.clip = clip;
                ef
            };
            // Ensure clip is preserved if decorative on drawing was false.
            if !needs_comp && drawing {
                effect.outline = false;
            }
            body = self.with_effect(&body, effect);
        }
        body = self.rotated(&place, rot, body);
        if let Some(skew) = self.skew_of(&place) {
            body = format!("skew(ax: {}deg, reflow: false, {body})", num(skew));
        }
        if let Some(sh) = &place.shadow {
            let el_radius = match e {
                Element::Rect(s) => s.radius.as_ref(),
                Element::Image(i) => i.radius.as_ref(),
                Element::Group(g) => g.radius.as_ref(),
                _ => None,
            };
            self.emit_shadow(e, sh, &place, &x, &y, fx, fy, rot, scaled, el_radius);
        }
        let placed = format!("mt-at({x}, {y}, {}, {}, {body})", num(fx), num(fy));
        if let Some(id) = place.id.as_deref().filter(|id| self.labels && super::label_safe(id)) {
            // A marker at the element's position, for locating it.
            self.raw(&format!("#place(top + left, dx: {x}, dy: {y}, [#metadata({}) <{id}>])\n", str_lit(id)));
        }
        self.wrap_when(place.when.as_deref(), &placed);
        self.placed_node(place.id.as_deref(), if place.decorative == Some(true) { "decorative" } else { e.kind() }, start);
    }

    /// `body` turned by `rot` degrees about the element's `origin` (its centre
    /// by default), keeping its place in the layout.
    fn rotated(&self, place: &Place, rot: f64, body: String) -> String {
        if rot == 0.0 {
            return body;
        }
        match &place.origin {
            Some(Origin::Point([px, py])) if px.pt().is_some() && py.pt().is_some() => {
                // Turn about the top-left corner, then move the pivot back.
                let (px, py) = (px.pt().unwrap_or(0.0), py.pt().unwrap_or(0.0));
                let (sin, cos) = rot.to_radians().sin_cos();
                let (dx, dy) = (px - (px * cos - py * sin), py - (px * sin + py * cos));
                format!("move(dx: {}pt, dy: {}pt, rotate({}deg, origin: top + left, reflow: false, {body}))", num(dx), num(dy), num(rot))
            }
            Some(Origin::Word(w)) => format!("rotate({}deg, origin: {}, reflow: false, {body})", num(rot), origin_align(w)),
            _ => format!("mt-rot({}deg, {body})", num(rot)),
        }
    }

    fn skew_of(&self, p: &Place) -> Option<f64> {
        p.skew.filter(|s| *s != 0.0).map(|s| -s)
    }

    fn wrap_when(&mut self, cond: Option<&str>, body: &str) {
        match cond {
            Some(c) if !c.trim().is_empty() => self.emit(&format!("#context if {} {{ {body} }}\n", when(c))),
            _ => self.emit(&format!("#{body}\n")),
        }
    }

    /// Like `wrap_when`, without consuming pending `self.splices` (used for
    /// auxiliary layers like shadows emitted ahead of an already-captured body).
    fn wrap_when_raw(&mut self, cond: Option<&str>, body: &str) {
        match cond {
            Some(c) if !c.trim().is_empty() => self.raw(&format!("#context if {} {{ {body} }}\n", when(c))),
            _ => self.raw(&format!("#{body}\n")),
        }
    }

    /// A file made by the compiler, served under `/@mt/`.
    /// The curve for a clip shape, in the element's coordinates.
    fn clip_curve(&mut self, shape: &str, place: &Place) -> Option<typst::visualize::Curve> {
        let (w, h) = (place.w.and_then(|w| w.pt()), place.h.and_then(|h| h.pt()));
        if shape.trim() == "ellipse" && (w.is_none() || h.is_none()) {
            self.problem(format!("{}: an ellipse clip needs w and h in points", place.id.as_deref().unwrap_or("an element")));
            return None;
        }
        match crate::effects::clip_curve(shape, w.unwrap_or(0.0), h.unwrap_or(0.0)) {
            Ok(c) => Some(c),
            Err(e) => {
                self.problem(format!("{}: {e}", place.id.as_deref().unwrap_or("an element")));
                None
            }
        }
    }

    /// Resolves any non-box `Clip` (`Clip::Shape`, `ClipSpec::Path`, `ClipSpec::Text`) into a vector `Curve`.
    fn resolve_clip(&mut self, clip: &Clip, place: &Place) -> Option<typst::visualize::Curve> {
        match clip {
            Clip::Box(_) => None,
            Clip::Shape(s) => self.clip_curve(s, place),
            Clip::Spec(ClipSpec::Path { d, viewbox }) => {
                let w = place.w.and_then(|l| l.pt()).unwrap_or(0.0);
                let h = place.h.and_then(|l| l.pt()).unwrap_or(0.0);
                match crate::glyphs::scaled_clip_curve(d, *viewbox, w, h) {
                    Ok(c) => Some(c),
                    Err(e) => {
                        self.problem(format!("{}: {e}", place.id.as_deref().unwrap_or("an element")));
                        None
                    }
                }
            }
            Clip::Spec(ClipSpec::Text(ct)) => self.clip_text_curve(ct, place),
        }
    }

    /// Shapes `ClipText` directly into a vector `Curve` in the element's coordinates.
    fn clip_text_curve(&mut self, ct: &ClipText, place: &Place) -> Option<typst::visualize::Curve> {
        let base = ct.span.as_ref().and_then(|s| self.doc.design.spans.get(s).cloned()).unwrap_or_default();
        let t: TextStyle = base.with(&ct.style);
        let fams = {
            let f = self.families(&t);
            let f = if f.is_empty() { self.families(&self.doc.design.style("").text) } else { f };
            if f.is_empty() {
                let mut fb = vec!["Libertinus Serif".to_string()];
                fb.extend(self.fonts.families());
                fb
            } else {
                f
            }
        };
        let weight = t.weight.as_ref().map(weight_number).unwrap_or(400);
        let Some(font) = pick(self.fonts, &fams, weight, t.italic.unwrap_or(false)) else {
            self.problem(format!("clip text: no font found for {}", fams.join(", ")));
            return None;
        };
        let size = t.size.map_or(24.0, |s| s.resolve(24.0, 0.0));
        let tracking = t.tracking.map_or(0.0, |tr| tr.resolve(size, 0.0));
        let text = match t.case {
            Some(matenadar_model::style::Case::Upper) => ct.text.to_uppercase(),
            Some(matenadar_model::style::Case::Lower) => ct.text.to_lowercase(),
            _ => ct.text.clone(),
        };
        let features = t.features.clone().unwrap_or_default();
        let align = match ct.align.as_deref() {
            Some("center") => 0.5,
            Some("right") => 1.0,
            _ => 0.0,
        };
        let valign = match ct.valign.as_deref() {
            Some("middle") | Some("center") => 0.5,
            Some("bottom") => 1.0,
            _ => 0.0,
        };
        let mut variations: Vec<([u8; 4], f32)> = vec![(*b"wght", weight as f32), (*b"opsz", size as f32)];
        if let Some(st) = t.stretch {
            variations.push((*b"wdth", st as f32));
        }
        for (tag, v) in t.variations.iter().flatten() {
            if let Ok(tag) = <[u8; 4]>::try_from(tag.as_bytes()) {
                variations.retain(|(t, _)| *t != tag);
                variations.push((tag, *v as f32));
            }
        }
        let spec = LetterSpec {
            text: &text,
            font: &font,
            size_pt: size,
            tracking_pt: tracking,
            features: &features,
            fill: "#000000",
            stroke: None,
            line_height: match t.line_height {
                Some(matenadar_model::style::LineHeight::Factor(f)) => f,
                Some(matenadar_model::style::LineHeight::Length(len)) if size > 0.0 => len.resolve(size, size * 100.0) / size,
                _ => 1.15,
            },
            align,
            width_pt: place.w.and_then(|w| w.pt()),
            variations,
            path: None,
            start_pt: None,
        };
        match crate::glyphs::text_clip_curve(&spec, valign, place.h.and_then(|h| h.pt())) {
            Ok(c) => Some(c),
            Err(err) => {
                self.problem(format!("clip text: {err}"));
                None
            }
        }
    }

    /// Computes the local-coordinate vector curve that clips an element's `backdrop_blur`.
    fn backdrop_clip_for(&mut self, e: &Element, place: &Place, explicit_clip: Option<&typst::visualize::Curve>) -> Option<typst::visualize::Curve> {
        if let Some(c) = explicit_clip {
            return Some(c.clone());
        }
        let (w, h) = (place.w.and_then(|l| l.pt())?, place.h.and_then(|l| l.pt())?);
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        match e {
            Element::Ellipse(_) => Some(crate::blur::ellipse_typst_curve(w, h)),
            Element::Path(p) => crate::glyphs::scaled_clip_curve(&p.d, p.viewbox, w, h).ok(),
            Element::Rect(s) => s.radius.as_ref().map(|r| crate::blur::rounded_rect_typst_curve(w, h, resolve_radii_pt(Some(r)))),
            Element::Group(g) => g.radius.as_ref().map(|r| crate::blur::rounded_rect_typst_curve(w, h, resolve_radii_pt(Some(r)))),
            Element::Image(i) => i.radius.as_ref().map(|r| crate::blur::rounded_rect_typst_curve(w, h, resolve_radii_pt(Some(r)))),
            Element::Text(t) => t.radius.as_ref().map(|r| crate::blur::rounded_rect_typst_curve(w, h, resolve_radii_pt(Some(r)))),
            _ => None,
        }
    }

    /// Resolves `ImageEl.mask` into a deterministic `ResolvedImageMask` for lazy image materialization.
    fn resolve_image_mask(&mut self, m: &ImageMask, place: &Place, asset_path: Option<&str>) -> Option<crate::tone::ResolvedImageMask> {
        if m.is_empty() {
            return None;
        }
        let mut bw = place.w.and_then(|l| l.pt());
        let mut bh = place.h.and_then(|l| l.pt());
        if (bw.is_none() || bh.is_none())
            && let Some(orig) = asset_path
            && let Some(info) = self.assets.header_info(orig)
            && info.width > 0
            && info.height > 0
        {
            let aspect = info.width as f64 / info.height as f64;
            match (bw, bh) {
                (Some(w), None) => bh = Some(w / aspect),
                (None, Some(h)) => bw = Some(h * aspect),
                (None, None) => {
                    let dpi = info.dpi.unwrap_or(72.0);
                    bw = Some(info.width as f64 * 72.0 / dpi);
                    bh = Some(info.height as f64 * 72.0 / dpi);
                }
                _ => {}
            }
        }
        let (bw, bh) = (bw.unwrap_or(100.0).max(1.0), bh.unwrap_or(100.0).max(1.0));
        let (feather_x, feather_y) = match m.feather {
            Some(f) => match f {
                Length::Pct(p) => ((p / 100.0).clamp(0.0, 0.5), (p / 100.0).clamp(0.0, 0.5)),
                other => {
                    let pt = other.resolve(11.0, bw.min(bh)).max(0.0);
                    ((pt / bw).clamp(0.0, 0.5), (pt / bh).clamp(0.0, 0.5))
                }
            },
            None => (0.0, 0.0),
        };
        let gradient = m.gradient.as_ref().map(|g| match g {
            Gradient::Linear { angle, stops } => crate::tone::ResolvedMaskGradient::Linear {
                angle_deg: *angle,
                stops: stops.iter().map(|(c, at)| (self.pal.rgba(c), *at)).collect(),
            },
            Gradient::Radial { stops, center, radius } => crate::tone::ResolvedMaskGradient::Radial {
                center: center.unwrap_or((0.5, 0.5)),
                radius: radius.unwrap_or(0.5),
                stops: stops.iter().map(|(c, at)| (self.pal.rgba(c), *at)).collect(),
            },
        });
        let (mask_src, mask_version) = match &m.src {
            Some(src) => match self.asset(src) {
                Some(p) => {
                    let v = self.assets.version(&p).unwrap_or(0);
                    (Some(p), v)
                }
                None => (None, 0),
            },
            None => (None, 0),
        };
        let resolved = crate::tone::ResolvedImageMask {
            feather_x,
            feather_y,
            shape_ellipse: m.shape.as_deref() == Some("ellipse"),
            gradient,
            mask_src,
            mask_version,
            mask_alpha_mode: m.mode.as_deref() == Some("alpha"),
            invert: m.invert.unwrap_or(false),
        };
        (!resolved.is_empty()).then_some(resolved)
    }

    /// Emits a `PathEl` as a native Typst `curve(...)` (supporting solid colours, linear/radial
    /// gradients, spot colours, and optional image fill clipped to the path with vector stroke on top).
    fn path_element(&mut self, p: &matenadar_model::element::PathEl, place: &Place, scaled: bool, inner_op: f64) -> String {
        let (w, h) = (pt_of(place.w), pt_of(place.h));
        let bez = match kurbo::BezPath::from_svg(&p.d) {
            Ok(mut path) => {
                if let Some([vx, vy, vw, vh]) = p.viewbox
                    && vw > 0.0
                    && vh > 0.0
                    && w > 0.0
                    && h > 0.0
                {
                    let sx = w / vw;
                    let sy = h / vh;
                    let aff = kurbo::Affine::new([sx, 0.0, 0.0, sy, -vx * sx, -vy * sy]);
                    path.apply_affine(aff);
                }
                path
            }
            Err(e) => {
                self.problem(format!("{}: the path can't be read: {e}", place.id.as_deref().unwrap_or("path")));
                return "none".into();
            }
        };
        let curve_cmds = bezpath_to_typst_curve_args(&bez);
        let fill_rule_arg = match p.fill_rule.as_deref() {
            Some("even-odd") => ", fill-rule: \"even-odd\"",
            _ => "",
        };
        let fill_expr = p.fill.as_ref().map(|f| self.pal.fill(f)).unwrap_or_else(|| "none".into());
        let stroke_expr = p.stroke.as_ref().map(|s| self.pal.stroke(s, scaled)).unwrap_or_else(|| "none".into());

        if let Some(img_src) = &p.image {
            let asset = self.asset(img_src);
            let shown = asset.as_ref().map(|ap| self.picture_with_opacity(ap, None, inner_op));
            let fit = p.fit.as_deref().unwrap_or("cover");
            let img_body = match (&asset, &shown, p.focus) {
                (Some(orig), Some(sp), Some((fx, fy))) if fit == "cover" && w > 0.0 && h > 0.0 => {
                    if let Some(info) = self.assets.header_info(orig) {
                        let scale = (w / info.width as f64).max(h / info.height as f64);
                        let (sw, sh) = (info.width as f64 * scale, info.height as f64 * scale);
                        format!(
                            "box(width: {}pt, height: {}pt, clip: true, place(top + left, dx: {}pt, dy: {}pt, image({}, width: {}pt, height: {}pt)))",
                            num(w),
                            num(h),
                            num(-(sw - w) * fx.clamp(0.0, 1.0)),
                            num(-(sh - h) * fy.clamp(0.0, 1.0)),
                            str_lit(sp),
                            num(sw),
                            num(sh)
                        )
                    } else {
                        format!("image({}, width: {}pt, height: {}pt, fit: {})", str_lit(sp), num(w), num(h), str_lit(fit))
                    }
                }
                (_, Some(sp), _) => format!("image({}, width: {}pt, height: {}pt, fit: {})", str_lit(sp), num(w), num(h), str_lit(fit)),
                _ => format!("rect(width: {}pt, height: {}pt, fill: luma(88%), stroke: 0.5pt + red)", num(w), num(h)),
            };
            let clip_curve = crate::glyphs::bezpath_to_curve(&bez);
            let mut ef = Effect::new(1.0, false);
            ef.clip = Some(clip_curve);
            let clipped_img = self.with_effect(&img_body, ef);
            let mut layers = String::new();
            if p.fill.is_some() {
                layers.push_str(&format!(
                    "place(top + left, curve(fill: {fill_expr}, stroke: none{fill_rule_arg}, {curve_cmds})); "
                ));
            }
            layers.push_str(&format!("place(top + left, {clipped_img}); "));
            if p.stroke.is_some() {
                layers.push_str(&format!(
                    "place(top + left, curve(fill: none, stroke: {stroke_expr}{fill_rule_arg}, {curve_cmds})); "
                ));
            }
            return format!("box(width: {}pt, height: {}pt, {{ {layers} }})", num(w), num(h));
        }

        format!(
            "box(width: {}pt, height: {}pt, place(top + left, curve(fill: {fill_expr}, stroke: {stroke_expr}{fill_rule_arg}, {curve_cmds})))",
            num(w),
            num(h),
        )
    }

    /// Emits a hard vector shadow or a lazy Gaussian soft drop shadow before the element.
    #[allow(clippy::too_many_arguments)]
    fn emit_shadow(
        &mut self,
        e: &Element,
        sh: &matenadar_model::Shadow,
        place: &Place,
        x: &str,
        y: &str,
        fx: f64,
        fy: f64,
        rot: f64,
        scaled: bool,
        el_radius: Option<&Radius>,
    ) {
        let Some((w, h)) = place.w.zip(place.h) else { return };
        let blur_pt = sh.blur.and_then(|l| l.pt()).unwrap_or(0.0);
        let spread_pt = sh.spread.and_then(|l| l.pt()).unwrap_or(0.0);
        if blur_pt > 0.0
            && let (Some(w_pt), Some(h_pt)) = (w.pt(), h.pt())
            && w_pt > 0.0
            && h_pt > 0.0
        {
            let shape = match e {
                Element::Ellipse(_) => crate::blur::ShadowShape::Ellipse,
                Element::Path(p) => crate::blur::ShadowShape::Path { d: p.d.clone(), viewbox: p.viewbox },
                _ => crate::blur::ShadowShape::Rect { radii: resolve_radii_pt(el_radius) },
            };
            let translucent = self.element_is_translucent(e, place);
            let code = self.soft_shadow_code(shape, w_pt, h_pt, spread_pt, blur_pt, sh, place, x, y, fx, fy, rot, translucent);
            self.wrap_when_raw(place.when.as_deref(), &code);
            return;
        }
        let shape = if matches!(e, Element::Ellipse(_)) { "ellipse" } else { "rect" };
        let r = el_radius.map(|r| radius(r, scaled));
        let (sw, sh_h, sx_adj, sy_adj) = if spread_pt != 0.0
            && let (Some(w_pt), Some(h_pt)) = (w.pt(), h.pt())
        {
            (
                format!("{}pt", num((w_pt + 2.0 * spread_pt).max(0.5))),
                format!("{}pt", num((h_pt + 2.0 * spread_pt).max(0.5))),
                format!(" - {}pt", num(spread_pt)),
                format!(" - {}pt", num(spread_pt)),
            )
        } else {
            (w.typst(), h.typst(), String::new(), String::new())
        };
        let mut shadow = format!(
            "{shape}(width: {sw}, height: {sh_h}, fill: {}{})",
            self.pal.color(&sh.color),
            r.map(|r| format!(", radius: {r}")).filter(|_| shape == "rect").unwrap_or_default()
        );
        shadow = self.rotated(place, rot, shadow);
        if let Some(skew) = self.skew_of(place) {
            shadow = format!("skew(ax: {}deg, reflow: false, {shadow})", num(skew));
        }
        let code = format!("mt-at({x} + {}{sx_adj}, {y} + {}{sy_adj}, {}, {}, {shadow})", sh.dx.typst(), sh.dy.typst(), num(fx), num(fy));
        self.wrap_when_raw(place.when.as_deref(), &code);
    }

    fn fill_is_translucent(&self, fill: Option<&matenadar_model::style::Fill>) -> bool {
        match fill {
            None => true,
            Some(matenadar_model::style::Fill::Color(c)) => self.pal.rgba(c)[3] < 255,
            Some(matenadar_model::style::Fill::Gradient(g)) => {
                let stops = match g {
                    matenadar_model::style::Gradient::Linear { stops, .. }
                    | matenadar_model::style::Gradient::Radial { stops, .. } => stops,
                };
                stops.iter().any(|(c, _)| self.pal.rgba(c)[3] < 255)
            }
        }
    }

    fn element_is_translucent(&self, e: &Element, place: &Place) -> bool {
        if place.backdrop_blur.and_then(|l| l.pt()).is_some_and(|v| v > 0.0) {
            return true;
        }
        if place.opacity.unwrap_or(1.0) * self.opacity < 1.0 {
            return true;
        }
        match e {
            Element::Rect(s) | Element::Ellipse(s) => self.fill_is_translucent(s.fill.as_ref()),
            Element::Group(g) => self.fill_is_translucent(g.fill.as_ref()),
            Element::Path(p) => p.image.is_none() && self.fill_is_translucent(p.fill.as_ref()),
            Element::Text(t) => self.fill_is_translucent(t.fill.as_ref()),
            _ => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn soft_shadow_code(
        &mut self,
        shape: crate::blur::ShadowShape,
        w_pt: f64,
        h_pt: f64,
        spread_pt: f64,
        blur_pt: f64,
        sh: &matenadar_model::Shadow,
        place: &Place,
        x: &str,
        y: &str,
        fx: f64,
        fy: f64,
        rot: f64,
        translucent: bool,
    ) -> String {
        let pad_pt = crate::blur::shadow_pad_pt(blur_pt);
        let mut color = self.pal.rgba(&sh.color);
        let op = place.opacity.unwrap_or(1.0) * self.opacity;
        if op < 1.0 {
            color[3] = ((color[3] as f64) * op.clamp(0.0, 1.0)).round().clamp(0.0, 255.0) as u8;
        }
        let dx_pt = sh.dx.pt().unwrap_or(0.0);
        let dy_pt = sh.dy.pt().unwrap_or(0.0);
        let unskew_dx = match self.skew_of(place) {
            Some(ax) => dx_pt - dy_pt * ax.to_radians().tan(),
            None => dx_pt,
        };
        let (sin_r, cos_r) = rot.to_radians().sin_cos();
        let local_dx = unskew_dx * cos_r + dy_pt * sin_r;
        let local_dy = -unskew_dx * sin_r + dy_pt * cos_r;
        let knockout = if translucent {
            Some((local_dx, local_dy))
        } else {
            None
        };
        let spec = crate::blur::ShadowSpec { shape, w_pt, h_pt, spread_pt, blur_pt, pad_pt, color, knockout };
        let spec_id = typst::utils::hash128(&format!("{spec:?}"));
        let placeholder = crate::lazy_images::shadow_placeholder_svg(&spec, spec_id);
        let ph_hash = typst::utils::hash128(&placeholder);
        self.lazy_shadows.insert(ph_hash, spec);
        let vpath = self.file("svg", placeholder);
        let sw = (w_pt + 2.0 * spread_pt).max(0.5);
        let sh_h = (h_pt + 2.0 * spread_pt).max(0.5);
        let tw = sw + 2.0 * pad_pt;
        let th = sh_h + 2.0 * pad_pt;
        let ox = -(spread_pt + pad_pt);
        let oy = -(spread_pt + pad_pt);
        // Wrapping in a box of exact `(w_pt, h_pt)` keeps anchor, rotation origin, and skew
        // mathematically aligned with the element while letting the blur bleed outside unclipped.
        let mut shadow = format!(
            "box(width: {}pt, height: {}pt, place(top + left, dx: {}pt, dy: {}pt, image({}, width: {}pt, height: {}pt, fit: \"stretch\")))",
            num(w_pt),
            num(h_pt),
            num(ox),
            num(oy),
            str_lit(&vpath),
            num(tw),
            num(th),
        );
        shadow = self.rotated(place, rot, shadow);
        if let Some(skew) = self.skew_of(place) {
            shadow = format!("skew(ax: {}deg, reflow: false, {shadow})", num(skew));
        }
        format!("mt-at({x} + {}, {y} + {}, {}, {}, {shadow})", sh.dx.typst(), sh.dy.typst(), num(fx), num(fy))
    }

    /// A copy of the picture at `path` with its opacity scaled: an SVG
    /// wrapped in a translucent group, a raster image with its alpha
    /// multiplied. Kept between builds, so edits stay fast.
    pub(crate) fn faded(&mut self, path: &str, opacity: f64) -> Option<String> {
        let key = (path.to_string(), (opacity * 1000.0).round() as u64, self.assets.version(path)?);
        let cache = FADED_CACHE.get_or_init(Default::default);
        if let Some((_, data, ext)) = cache.lock().ok()?.iter().find(|(k, _, _)| *k == key).cloned() {
            return Some(self.file(ext, data));
        }
        let bytes = self.assets.read(path)?;
        let (data, ext) = if path.to_lowercase().ends_with(".svg") {
            let svg = std::str::from_utf8(&bytes).ok()?;
            (svg_group(svg, &format!(r#"opacity="{}""#, num(opacity))).into_bytes(), "svg")
        } else {
            crate::tone::apply_with_opacity(&bytes, None, opacity)?
        };
        if let Ok(mut c) = cache.lock() {
            if c.len() >= 32 {
                c.remove(0);
            }
            c.push((key, data.clone(), ext));
        }
        Some(self.file(ext, data))
    }

    pub fn file(&mut self, ext: &str, data: Vec<u8>) -> String {
        let path = self.virt.insert_hashed(ext, data);
        self.virt_keys.insert(path.clone());
        path
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    fn text_frame(&mut self, t: &TextFrame, place: &Place, x: &str, y: &str, fx: f64, fy: f64, rot: f64, scaled: bool, geom: Option<super::PageGeom>) {
        let style_name = t.style.clone();
        let st = match (&style_name, &t.set) {
            (Some(n), s) => self.style_with(n, s.as_ref()),
            (None, Some(s)) => self.style_with("", Some(s)),
            (None, None) => "mt-base".to_string(),
        };
        let size = style_name.as_deref().map(|n| self.doc.design.style(n)).unwrap_or_else(|| self.doc.design.style("")).text.size;
        let size_pt = size.map_or(11.0, |s| s.resolve(11.0, 0.0));
        let (it, ir, ib, il) = insets_pt(t.inset.as_ref(), size_pt);
        let auto_w = place.w.is_none();
        let w = place.w.unwrap_or(Length::Pct(100.0));
        let wi = match w {
            _ if auto_w => "auto".to_string(),
            Length::Pt(v) => format!("{}pt", num(v - il - ir)),
            other => other.typst(),
        };
        let shrink = t.fit.as_deref() == Some("shrink");
        let fit_width = t.fit.as_deref() == Some("width");
        let hi = place.h.and_then(|h| h.pt()).map(|h| h - it - ib);

        // The frame's paragraphs: its blocks, or its words with a blank line
        // between paragraphs. Those stay the frame's words, for the caret.
        let blocks: Vec<Block> = if !t.blocks.is_empty() {
            t.blocks.clone()
        } else {
            let frame = place.id.clone();
            paragraphs(&content_of(&t.text, &t.content))
                .into_iter()
                .enumerate()
                .map(|(i, (base, content))| {
                    let id = frame.as_ref().map(|f| if i == 0 { format!("{f}.p") } else { format!("{f}.p{}", i + 1) });
                    if let (Some(f), Some(id)) = (&frame, &id) {
                        // Only a `text` frame's first paragraph has been labelled (as `<id>.p`).
                        self.owners.insert(id.clone(), (f.clone(), base, i == 0 && t.text.is_some()));
                    }
                    Block::P(Para { id, content, ..Para::default() })
                })
                .collect()
        };

        let frame_w_pt = if !auto_w && t.columns.unwrap_or(1) <= 1 && !shrink && !fit_width && !scaled {
            place.w.and_then(|l| l.pt()).map(|v| (v - il - ir).max(0.0))
        } else {
            None
        };
        let saved_notes = self.notes.take();
        let saved_hug = std::mem::replace(&mut self.hug, fit_width || auto_w);
        let mut content = self.capture(|g2| g2.flow_with_width(&blocks, &st, shrink || fit_width || scaled, frame_w_pt));
        self.hug = saved_hug;
        self.notes = saved_notes;
        if let Some(cols) = t.columns.filter(|c| *c > 1) {
            content = format!("#columns({cols}, gutter: {})[{content}]", t.gutter.map(|g| g.typst()).unwrap_or_else(|| "12pt".into()));
        }
        let inner = if fit_width {
            let kmin = t.min_size.map(|m| (m.resolve(size_pt, 0.0) / size_pt).max(0.01)).unwrap_or(0.05);
            let kmax = t.max_size.map(|m| m.resolve(size_pt, 0.0) / size_pt).unwrap_or(100.0);
            format!("mt-fitw({wi}, {}, {}, k => [{content}])", num(kmin), num(kmax))
        } else if shrink {
            let kmin = t
                .min_size
                .map(|m| (m.resolve(size_pt, 0.0) / size_pt).clamp(0.05, 1.0))
                .unwrap_or(0.5);
            match &hi {
                Some(h) => format!("mt-shrink({wi}, {}pt, {}, k => [{content}])", num(*h), num(kmin)),
                None => format!("[{content}]"),
            }
        } else {
            format!("[{content}]")
        };
        let top_aligned = !matches!(t.valign.as_deref(), Some("middle") | Some("center") | Some("bottom"));
        let inline_ov = match (hi, shrink, &place.id) {
            (Some(h), false, Some(id)) if self.labels && top_aligned && t.columns.unwrap_or(1) <= 1 => {
                Some(self.register_overflow(id.clone(), h))
            }
            _ => None,
        };
        let ov_w = if auto_w { "auto" } else { "100%" };
        // Aligning the frame's content must not align what is inside it.
        // For top-aligned fixed-height frames, lay the content out inside an
        // unconstrained block so its labelled frame keeps its true height and
        // overflow is read directly after layout (no second `measure` pass).
        let inner = match (t.valign.as_deref(), inline_ov.as_deref()) {
            (Some("middle") | Some("center"), _) if hi.is_some() => format!("align(horizon, block(width: 100%, {{ set align(top); {inner} }}))"),
            (Some("bottom"), _) if hi.is_some() => format!("align(bottom, block(width: 100%, {{ set align(top); {inner} }}))"),
            (_, Some(key)) => format!(
                "block(width: {ov_w}, height: 100000pt, breakable: false, spacing: 0pt, [#block(width: {ov_w}, breakable: false, spacing: 0pt, {inner})<mt-ov-{key}>])"
            ),
            (_, None) => inner,
        };
        let mut args = vec![format!("width: {}", if auto_w { "auto".to_string() } else { w.typst() })];
        if let Some(h) = &place.h {
            args.push(format!("height: {}", h.typst()));
        }
        if let Some(i) = &t.inset {
            args.push(format!("inset: {}", insets(i, false)));
        }
        if let Some(f) = &t.fill {
            args.push(format!("fill: {}", self.pal.fill(f)));
        }
        if let Some(s) = &t.stroke {
            args.push(format!("stroke: {}", self.pal.border(s, false)));
            if let Some(o) = stroke_outset(s, place.stroke_align.as_deref(), false) {
                args.push(format!("outset: {o}"));
            }
        }
        if let Some(r) = &t.radius {
            args.push(format!("radius: {}", radius(r, false)));
        }
        if t.clip.as_ref().is_some_and(Clip::is_box) {
            args.push("clip: true".into());
        }
        let mut frame = format!("block({}, c)", args.join(", "));
        let blend = place.blend.filter(|b| !b.is_normal());
        let backdrop_blur_pt = place.backdrop_blur.and_then(|l| l.pt()).filter(|&v| v > 0.0);
        let local_op = place.opacity.unwrap_or(1.0);
        let isolate = place.isolate.unwrap_or(false);
        let needs_comp = blend.is_some() || isolate || backdrop_blur_pt.is_some();
        let op = if needs_comp { (local_op * self.opacity) as f32 } else { local_op as f32 };
        let clip = t.clip.as_ref().and_then(|c| self.resolve_clip(c, place));
        let backdrop_clip = backdrop_blur_pt.and_then(|_| {
            if let Some(c) = &clip {
                return Some(c.clone());
            }
            let (bw, bh) = (place.w.and_then(|l| l.pt())?, place.h.and_then(|l| l.pt())?);
            t.radius.as_ref().map(|r| crate::blur::rounded_rect_typst_curve(bw, bh, resolve_radii_pt(Some(r))))
        });
        if needs_comp || op < 1.0 || place.decorative == Some(true) || clip.is_some() {
            let effect = Effect {
                opacity: op.clamp(0.0, 1.0),
                outline: place.decorative == Some(true),
                clip,
                blend,
                isolate,
                backdrop_blur_pt,
                backdrop_clip,
            };
            frame = self.with_effect(&frame, effect);
        }
        if let Some(sc) = &t.scrim {
            // Behind the frame, out of its flow: the frame keeps its size.
            let paint = sc.color.as_ref().map(|c| self.pal.color(c)).unwrap_or_else(|| "white".into());
            let pad = sc.inset.clone().unwrap_or(matenadar_model::style::Insets::All(Length::Pt(6.0)));
            let (st, sr, sb, sl) = insets_pt(Some(&pad), size_pt);
            frame = format!(
                "context {{ let f = {frame}; let s = measure(f); box({{ place(top + left, dx: -{}pt, dy: -{}pt, mt-scrim(s.width + {}pt, s.height + {}pt, {paint}, {}, {}, {}, {})); f }}) }}",
                num(sl),
                num(st),
                num(sl + sr),
                num(st + sb),
                num(sc.opacity.unwrap_or(0.8).clamp(0.0, 1.0)),
                sc.feather.map(|f| f.typst()).unwrap_or_else(|| "0pt".into()),
                sc.radius.map(|r| r.typst()).unwrap_or_else(|| "0pt".into()),
                str_lit(sc.shape.as_deref().unwrap_or("rect")),
            );
        }
        frame = self.rotated(place, rot, frame);
        if let Some(skew) = self.skew_of(place) {
            frame = format!("skew(ax: {}deg, reflow: false, {frame})", num(skew));
        }
        let check = match (&hi, shrink, &place.id) {
            (Some(h), false, Some(id)) if self.labels && inline_ov.is_none() => format!("; mt-overflow({}, {wi}, {}pt, c)", str_lit(id), num(*h)),
            _ => String::new(),
        };
        // Anchored by the first baseline (as TikZ places text): shift the frame
        // up by the inset and the first line's top edge.
        let (y, fy) = match place.anchor.as_deref() {
            Some(a) if a.starts_with("baseline") => {
                let resolved = style_name.as_deref().map(|n| self.doc.design.style(n)).unwrap_or_else(|| self.doc.design.style(""));
                let resolved = match &t.set {
                    Some(over) => resolved.with(over),
                    None => resolved,
                };
                let first = self.first_baseline(&resolved);
                (format!("({y} - {}pt)", num(it + first)), 0.0)
            }
            _ => (y.to_string(), fy),
        };
        let y = y.as_str();
        let shadow = match &place.shadow {
            Some(sh) => {
                let blur_pt = sh.blur.and_then(|l| l.pt()).unwrap_or(0.0);
                let spread_pt = sh.spread.and_then(|l| l.pt()).unwrap_or(0.0);
                if blur_pt > 0.0
                    && let (Some(w_pt), Some(h_pt)) = (place.w.and_then(|l| l.pt()), place.h.and_then(|l| l.pt()))
                    && w_pt > 0.0
                    && h_pt > 0.0
                {
                    let shape = crate::blur::ShadowShape::Rect { radii: resolve_radii_pt(t.radius.as_ref()) };
                    let translucent = place.backdrop_blur.and_then(|l| l.pt()).is_some_and(|v| v > 0.0)
                        || place.opacity.unwrap_or(1.0) * self.opacity < 1.0
                        || self.fill_is_translucent(t.fill.as_ref());
                    let code = self.soft_shadow_code(shape, w_pt, h_pt, spread_pt, blur_pt, sh, place, x, y, fx, fy, rot, translucent);
                    self.wrap_when_raw(place.when.as_deref(), &code);
                    String::new()
                } else if blur_pt <= 0.0
                    && let (Some(w_pt), Some(h_pt)) = (place.w.and_then(|l| l.pt()), place.h.and_then(|l| l.pt()))
                    && w_pt > 0.0
                    && h_pt > 0.0
                {
                    let r = t.radius.as_ref().map(|r| format!(", radius: {}", radius(r, false))).unwrap_or_default();
                    let sw = (w_pt + 2.0 * spread_pt).max(0.5);
                    let sh_h = (h_pt + 2.0 * spread_pt).max(0.5);
                    let mut box_ = format!("rect(width: {}pt, height: {}pt, fill: {}{r})", num(sw), num(sh_h), self.pal.color(&sh.color));
                    box_ = self.rotated(place, rot, box_);
                    let code = format!(
                        "mt-at({x} + {} - {}pt, {y} + {} - {}pt, {}, {}, {box_})",
                        sh.dx.typst(),
                        num(spread_pt),
                        sh.dy.typst(),
                        num(spread_pt),
                        num(fx),
                        num(fy)
                    );
                    self.wrap_when_raw(place.when.as_deref(), &code);
                    String::new()
                } else {
                    let r = t.radius.as_ref().map(|r| format!(", radius: {}", radius(r, false))).unwrap_or_default();
                    let box_ = format!("rect(width: s.width, height: s.height, fill: {}{r})", self.pal.color(&sh.color));
                    let box_ = self.rotated(place, rot, box_);
                    format!(
                        "let s = measure(block({}, c)); mt-at({x} + {}, {y} + {}, {}, {}, {box_}); ",
                        args.iter().filter(|a| a.starts_with("width") || a.starts_with("height") || a.starts_with("inset")).cloned().collect::<Vec<_>>().join(", "),
                        sh.dx.typst(),
                        sh.dy.typst(),
                        num(fx),
                        num(fy)
                    )
                }
            }
            None => String::new(),
        };
        // Kept in the safe zone: placed, then moved inside it at layout.
        let zone = match (&t.safe, &geom) {
            (Some(matenadar_model::element::Safe::Margins(true)), Some(g)) => Some((g.margins, g.mirrored, g)),
            (Some(matenadar_model::element::Safe::Inset(l)), Some(g)) => {
                let v = l.resolve(size_pt, g.w);
                Some(([v; 4], false, g))
            }
            _ => None,
        };
        let at = match zone {
            Some((m, mirrored, g)) => format!(
                "mt-safe-at({x}, {y}, {}, {}, ({}pt, {}pt, {}pt, {}pt), {mirrored}, ({}pt, {}pt), {frame})",
                num(fx),
                num(fy),
                num(m[0]),
                num(m[1]),
                num(m[2]),
                num(m[3]),
                num(g.w),
                num(g.h)
            ),
            None => format!("mt-at({x}, {y}, {}, {}, {frame})", num(fx), num(fy)),
        };
        let code = if shadow.is_empty() {
            format!("{{ let c = {inner}; {at}{check} }}")
        } else {
            format!("context {{ let c = {inner}; {shadow}{at}{check} }}")
        };
        self.wrap_when(place.when.as_deref(), &code);
    }

    fn lettering(&mut self, l: &Lettering, place: &Place, op: f64) -> String {
        let base = l.span.as_ref().and_then(|s| self.doc.design.spans.get(s).cloned()).unwrap_or_default();
        let t: TextStyle = base.with(&l.style);
        let fams = {
            let f = self.families(&t);
            let f = if f.is_empty() { self.families(&self.doc.design.style("").text) } else { f };
            if f.is_empty() {
                let mut fb = vec!["Libertinus Serif".to_string()];
                fb.extend(self.fonts.families());
                fb
            } else {
                f
            }
        };
        let weight = t.weight.as_ref().map(weight_number).unwrap_or(400);
        let font = match pick(self.fonts, &fams, weight, t.italic.unwrap_or(false)) {
            Some(f) => f,
            None => {
                self.problem(format!("lettering: no font found for {}", fams.join(", ")));
                return "none".into();
            }
        };
        let size = t.size.map_or(12.0, |s| s.resolve(12.0, 0.0));
        let tracking = t.tracking.map_or(0.0, |tr| tr.resolve(size, 0.0));
        let fill = t.color.as_ref().map(|c| self.pal.svg(c)).unwrap_or_else(|| "#000000".into());
        let stroke = t.outline.as_ref().map(|s| match s {
            Stroke::Color(c) => (self.pal.svg(c), 1.0),
            Stroke::Full(spec) => (
                spec.color.as_ref().map(|c| self.pal.svg(c)).unwrap_or_else(|| fill.clone()),
                spec.width.map_or(1.0, |w| w.resolve(size, 0.0)),
            ),
        });
        let text = match t.case {
            Some(matenadar_model::style::Case::Upper) => l.text.to_uppercase(),
            Some(matenadar_model::style::Case::Lower) => l.text.to_lowercase(),
            _ => l.text.clone(),
        };
        let features = t.features.clone().unwrap_or_default();
        let align = match l.align.as_deref() {
            Some("center") => 0.5,
            Some("right") => 1.0,
            _ => 0.0,
        };
        // Variable fonts: the same axes Typst sets for text.
        let mut variations: Vec<([u8; 4], f32)> = vec![(*b"wght", weight as f32), (*b"opsz", size as f32)];
        if let Some(st) = t.stretch {
            variations.push((*b"wdth", st as f32));
        }
        for (tag, v) in t.variations.iter().flatten() {
            if let Ok(tag) = <[u8; 4]>::try_from(tag.as_bytes()) {
                variations.retain(|(t, _)| *t != tag);
                variations.push((tag, *v as f32));
            }
        }
        let spec = LetterSpec {
            text: &text,
            font: &font,
            size_pt: size,
            tracking_pt: tracking,
            features: &features,
            fill: &fill,
            stroke: stroke.as_ref().map(|(c, w)| (c.as_str(), *w)),
            line_height: match t.line_height {
                Some(matenadar_model::style::LineHeight::Factor(f)) => f,
                Some(matenadar_model::style::LineHeight::Length(len)) if size > 0.0 => len.resolve(size, size * 100.0) / size,
                _ => 1.2,
            },
            align,
            width_pt: place.w.and_then(|w| w.pt()),
            variations,
            path: l.path.as_deref(),
            start_pt: None,
        };
        // A share of the path needs its length: measure it first.
        let spec = match (&l.path, l.start) {
            (Some(_), Some(start)) => {
                let length = crate::glyphs::path_length(l.path.as_deref().unwrap_or("")).unwrap_or(0.0);
                LetterSpec { start_pt: Some(start.resolve(size, length)), ..spec }
            }
            _ => spec,
        };
        match letter(&spec) {
            Ok(out) => {
                let svg = if op < 1.0 { svg_group(&out.svg, &format!(r#"opacity="{}""#, num(op))) } else { out.svg };
                let path = self.file("svg", svg.into_bytes());
                let image = format!("image({}, width: {}pt, height: {}pt)", str_lit(&path), num(out.width_pt), num(out.height_pt));
                if l.path.is_some() {
                    // Placed by the path's own coordinates, in a box that ends where the drawing does.
                    let (ox, oy) = out.offset;
                    let w = place.w.map(|w| w.typst()).unwrap_or_else(|| format!("{}pt", num((ox + out.width_pt).max(0.0))));
                    let h = place.h.map(|h| h.typst()).unwrap_or_else(|| format!("{}pt", num((oy + out.height_pt).max(0.0))));
                    format!("box(width: {w}, height: {h}, place(top + left, dx: {}pt, dy: {}pt, {image}))", num(ox), num(oy))
                } else {
                    image
                }
            }
            Err(err) => {
                self.problem(format!("lettering: {err}"));
                "none".into()
            }
        }
    }

    fn letter_grid(&mut self, g: &LetterGrid, place: &Place, scaled: bool) -> String {
        let rows: Vec<Vec<GridCell>> = g
            .rows
            .iter()
            .map(|r| match r {
                GridRow::Letters(s) => s.chars().filter(|c| !c.is_whitespace()).map(|c| GridCell::Text(c.to_string())).collect(),
                GridRow::Cells(cells) => cells.clone(),
            })
            .collect();
        let ncols = rows.iter().map(Vec::len).max().unwrap_or(0).max(1);
        let nrows = rows.len().max(1);
        let cw = match (g.cell, place.w) {
            (Some(c), _) => c.resolve(11.0, 0.0),
            (None, Some(w)) => w.resolve(11.0, 0.0) / ncols as f64,
            _ => 18.0,
        };
        let ch = g.cell_h.map_or(cw, |c| c.resolve(11.0, 0.0));
        let span = {
            let mut t = match &g.style {
                Some(n) if self.doc.design.styles.contains_key(n) => self.doc.design.style(n).text,
                Some(n) => self.doc.design.spans.get(n).cloned().unwrap_or_default(),
                None => TextStyle::default(),
            };
            if let Some(s) = &g.set {
                t = t.with(s);
            }
            self.text_dict(&t, None)
        };
        let mut out = format!(
            "box(width: {}pt, height: {}pt{}{}{}, {{ ",
            num(cw * ncols as f64),
            num(ch * nrows as f64),
            g.fill.as_ref().map(|f| format!(", fill: {}", self.pal.fill(f))).unwrap_or_default(),
            g.frame.as_ref().map(|s| format!(", stroke: {}", self.pal.stroke(s, scaled))).unwrap_or_default(),
            g.radius.as_ref().map(|r| format!(", radius: {}", radius(r, scaled))).unwrap_or_default(),
        );
        out.push_str(&format!("let sp = {span}; "));
        for hl in &g.highlights {
            let fill = hl.fill.as_ref().map(|c| self.pal.color(c)).unwrap_or_else(|| "none".into());
            let stroke = hl.stroke.as_ref().map(|s| self.pal.stroke(s, scaled)).unwrap_or_else(|| "none".into());
            let t = hl.thickness.unwrap_or(0.78) * ch.min(cw);
            if hl.shape.as_deref() == Some("cells") {
                let (r0, c0) = hl.from;
                let (r1, c1) = hl.to;
                let steps = (r1 as i64 - r0 as i64).abs().max((c1 as i64 - c0 as i64).abs());
                for i in 0..=steps {
                    let r = r0 as f64 + (r1 as f64 - r0 as f64) * i as f64 / steps.max(1) as f64;
                    let c = c0 as f64 + (c1 as f64 - c0 as f64) * i as f64 / steps.max(1) as f64;
                    out.push_str(&format!(
                        "place(top + left, dx: {}pt, dy: {}pt, rect(width: {}pt, height: {}pt, fill: {fill}, stroke: {stroke})); ",
                        num(c * cw),
                        num(r * ch),
                        num(cw),
                        num(ch)
                    ));
                }
                continue;
            }
            let (x0, y0) = ((hl.from.1 as f64 + 0.5) * cw, (hl.from.0 as f64 + 0.5) * ch);
            let (x1, y1) = ((hl.to.1 as f64 + 0.5) * cw, (hl.to.0 as f64 + 0.5) * ch);
            let len = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt() + t;
            let angle = (y1 - y0).atan2(x1 - x0).to_degrees();
            let (mx, my) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
            out.push_str(&format!(
                "place(top + left, dx: {}pt, dy: {}pt, rotate({}deg, origin: center + horizon, reflow: false, rect(width: {}pt, height: {}pt, radius: {}pt, fill: {fill}, stroke: {stroke}))); ",
                num(mx - len / 2.0),
                num(my - t / 2.0),
                num(angle),
                num(len),
                num(t),
                num(t / 2.0)
            ));
        }
        let lines = g.lines.as_ref().map(|s| self.pal.stroke(s, scaled)).unwrap_or_else(|| "none".into());
        for (r, row) in rows.iter().enumerate() {
            for (c, cell) in row.iter().enumerate() {
                let (mut text, fill, number, color, block, weight, cspan) = match cell {
                    GridCell::Text(t) => (t.clone(), None, None, None, false, None, None),
                    GridCell::Full(s) => (
                        s.text.clone().unwrap_or_default(),
                        s.fill.as_ref().map(|f| self.pal.fill(f)),
                        s.number.clone(),
                        s.color.as_ref().map(|c| self.pal.color(c)),
                        s.block == Some(true),
                        s.weight.as_ref().map(weight_number),
                        s.span.as_ref().map(|n| self.span_var(n)),
                    ),
                };
                let (given, circled) = match cell {
                    GridCell::Full(s) => (s.given == Some(true), s.circle == Some(true)),
                    GridCell::Text(_) => (false, false),
                };
                // The puzzle keeps only what it gives.
                if g.blank == Some(true) && !given {
                    text.clear();
                }
                let ring = if circled && !block {
                    format!(
                        "place(center + horizon, circle(radius: {}pt, fill: none, stroke: {})); ",
                        num(cw.min(ch) * 0.4),
                        g.lines.as_ref().map(|s| self.pal.stroke(s, scaled)).unwrap_or_else(|| "0.6pt + black".into())
                    )
                } else {
                    String::new()
                };
                let fill = if block { Some(fill.unwrap_or_else(|| "black".into())) } else { fill };
                let mut letter = format!("[{}]", super::escape::escape(&text).0);
                if let Some(cs) = cspan {
                    letter = format!("mt-span({cs}, {letter})");
                }
                let mut targs = Vec::new();
                if let Some(c) = color {
                    targs.push(format!("fill: {c}"));
                }
                if let Some(w) = weight {
                    targs.push(format!("weight: {w}"));
                }
                if !targs.is_empty() {
                    letter = format!("text({}, {letter})", targs.join(", "));
                }
                let num_part = number
                    .map(|n| format!("place(top + left, dx: 1.5pt, dy: 1pt, text(size: {}pt, [{}])); ", num(ch * 0.28), super::escape::escape(&n).0))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "place(top + left, dx: {}pt, dy: {}pt, box(width: {}pt, height: {}pt, stroke: {lines}{}, {{ {ring}{num_part}{} }})); ",
                    num(c as f64 * cw),
                    num(r as f64 * ch),
                    num(cw),
                    num(ch),
                    fill.map(|f| format!(", fill: {f}")).unwrap_or_default(),
                    if block || text.is_empty() {
                        "none".to_string()
                    } else {
                        format!("align(center + horizon, text(top-edge: \"cap-height\", bottom-edge: \"baseline\", mt-span(sp, {letter})))")
                    }
                ));
            }
        }
        // Heavier lines where one region meets another, and round the grid.
        if let Some(regions) = &g.regions {
            let pen = self.cap_pen(g.region_lines.as_ref().or(g.frame.as_ref()), 1.5);
            let mut segs = String::new();
            for r in 0..nrows {
                for c in 0..ncols {
                    let here = regions.of(r, c);
                    if c + 1 < ncols && here != regions.of(r, c + 1) {
                        let x = (c + 1) as f64 * cw;
                        segs.push_str(&format!("({}, {}, {}, {}), ", num(x), num(r as f64 * ch), num(x), num((r + 1) as f64 * ch)));
                    }
                    if r + 1 < nrows && here != regions.of(r + 1, c) {
                        let y = (r + 1) as f64 * ch;
                        segs.push_str(&format!("({}, {}, {}, {}), ", num(c as f64 * cw), num(y), num((c + 1) as f64 * cw), num(y)));
                    }
                }
            }
            out.push_str(&format!(
                "for (x1, y1, x2, y2) in ({segs}) {{ place(top + left, line(start: (x1 * 1pt, y1 * 1pt), end: (x2 * 1pt, y2 * 1pt), stroke: {pen})) }}; "
            ));
            if g.frame.is_none() {
                out.push_str(&format!(
                    "place(top + left, rect(width: {}pt, height: {}pt, fill: none, stroke: {pen})); ",
                    num(cw * ncols as f64),
                    num(ch * nrows as f64)
                ));
            }
        }
        out.push_str("})");
        out
    }

    /// A stroke with square caps, so lines that meet leave no notch.
    fn cap_pen(&self, s: Option<&Stroke>, default_w: f64) -> String {
        let (w, color) = match s {
            Some(Stroke::Color(c)) => (default_w, self.pal.color(c)),
            Some(Stroke::Full(spec)) => (
                spec.width.map(|w| w.resolve(11.0, 0.0)).unwrap_or(default_w),
                spec.color.as_ref().map(|c| self.pal.color(c)).unwrap_or_else(|| "black".into()),
            ),
            None => (default_w, "black".into()),
        };
        format!("(paint: {color}, thickness: {}pt, cap: \"square\")", num(w))
    }
}

/// The SVG with its root `viewBox` replaced (and its fixed size dropped, so
/// the placed box decides it).
fn with_viewbox(svg: &str, vb: &[f64; 4]) -> String {
    let Some(start) = svg.find("<svg") else { return svg.to_string() };
    let Some(end) = svg[start..].find('>').map(|e| start + e) else { return svg.to_string() };
    let mut tag = svg[start..end].to_string();
    for attr in ["viewBox", "width", "height"] {
        if let Some(i) = tag.find(&format!(" {attr}=")) {
            let q = tag[i + attr.len() + 2..].chars().next().unwrap_or('"');
            if let Some(j) = tag[i + attr.len() + 3..].find(q) {
                tag.replace_range(i..i + attr.len() + 4 + j, "");
            }
        }
    }
    tag.push_str(&format!(r#" viewBox="{} {} {} {}""#, num(vb[0]), num(vb[1]), num(vb[2]), num(vb[3])));
    format!("{}{}{}", &svg[..start], tag, &svg[end..])
}

fn resolve_radii_pt(r: Option<&Radius>) -> [f64; 4] {
    match r {
        None => [0.0; 4],
        Some(Radius::All(l)) => [l.resolve(11.0, 0.0).max(0.0); 4],
        Some(Radius::Corners(c)) => [
            c.top_left.map_or(0.0, |l| l.resolve(11.0, 0.0).max(0.0)),
            c.top_right.map_or(0.0, |l| l.resolve(11.0, 0.0).max(0.0)),
            c.bottom_right.map_or(0.0, |l| l.resolve(11.0, 0.0).max(0.0)),
            c.bottom_left.map_or(0.0, |l| l.resolve(11.0, 0.0).max(0.0)),
        ],
    }
}

fn bezpath_to_typst_curve_args(path: &kurbo::BezPath) -> String {
    let mut parts = Vec::new();
    let mut last = kurbo::Point::ZERO;
    let pt = |p: kurbo::Point| format!("({}pt, {}pt)", num(p.x), num(p.y));
    for el in path.elements() {
        match *el {
            kurbo::PathEl::MoveTo(p) => {
                parts.push(format!("curve.move({})", pt(p)));
                last = p;
            }
            kurbo::PathEl::LineTo(p) => {
                parts.push(format!("curve.line({})", pt(p)));
                last = p;
            }
            kurbo::PathEl::QuadTo(c, p) => {
                let c1 = last + (c - last) * (2.0 / 3.0);
                let c2 = p + (c - p) * (2.0 / 3.0);
                parts.push(format!("curve.cubic({}, {}, {})", pt(c1), pt(c2), pt(p)));
                last = p;
            }
            kurbo::PathEl::CurveTo(c1, c2, p) => {
                parts.push(format!("curve.cubic({}, {}, {})", pt(c1), pt(c2), pt(p)));
                last = p;
            }
            kurbo::PathEl::ClosePath => parts.push("curve.close()".into()),
        }
    }
    parts.join(", ")
}

fn pt_of(l: Option<Length>) -> f64 {
    l.map_or(0.0, |l| l.resolve(11.0, 0.0))
}

/// A rotation origin word as a Typst alignment.
fn origin_align(word: &str) -> &'static str {
    match word {
        "top-left" => "top + left",
        "top" => "top + center",
        "top-right" => "top + right",
        "left" => "horizon + left",
        "right" => "horizon + right",
        "bottom-left" => "bottom + left",
        "bottom" => "bottom + center",
        "bottom-right" => "bottom + right",
        _ => "center + horizon",
    }
}

/// A picture cut to `crop` and fitted into its box (`mt-crop` in the prelude).
pub(crate) fn crop_call(path: &str, c: &matenadar_model::element::Crop, w: Option<String>, h: Option<String>, fit: &str, focus: Option<(f64, f64)>) -> String {
    let (fx, fy) = focus.unwrap_or((0.5, 0.5));
    format!(
        "mt-crop({}, ({}, {}, {}, {}), width: {}, height: {}, fit: {}, focus: ({}, {}), draw: (w, h) => image({}, width: w, height: h, fit: \"stretch\"))",
        str_lit(path),
        num(c.x),
        num(c.y),
        num(c.w),
        num(c.h),
        w.unwrap_or_else(|| "auto".into()),
        h.unwrap_or_else(|| "auto".into()),
        str_lit(fit),
        num(fx.clamp(0.0, 1.0)),
        num(fy.clamp(0.0, 1.0)),
        str_lit(path)
    )
}

/// Inline content cut into paragraphs at each blank line in its words, each
/// with where its words start in the whole.
fn paragraphs(content: &[Inline]) -> Vec<(usize, Vec<Inline>)> {
    let mut out: Vec<(usize, Vec<Inline>)> = vec![(0, Vec::new())];
    let mut at = 0;
    for x in content {
        let text = match x {
            Inline::Plain(s) => s.as_str(),
            Inline::Run(r) => r.text.as_str(),
            other => {
                out.last_mut().expect("one paragraph at least").1.push(other.clone());
                continue;
            }
        };
        for (i, piece) in text.split("\n\n").enumerate() {
            if i > 0 {
                at += 2;
                out.push((at, Vec::new()));
            }
            let words = match x {
                Inline::Run(r) => Inline::Run(Run { text: piece.to_string(), ..r.clone() }),
                _ => Inline::Plain(piece.to_string()),
            };
            out.last_mut().expect("one paragraph at least").1.push(words);
            at += piece.len();
        }
    }
    out
}
