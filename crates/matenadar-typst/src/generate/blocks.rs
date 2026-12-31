//! Blocks: what flows through a section's pages and fills frames.

use std::sync::Arc;

use matenadar_model::Style;
use matenadar_model::block::{Block, Cell, Inline, ListItem, Para, content_of, plain_text};
use matenadar_model::style::Align;
use matenadar_model::units::num;

use super::inline::Words;
use super::names::Styled;
use super::typ::{insets, radius, str_lit};
use super::{Gen, label_safe};

/// How many balanced widths are kept, before starting over.
const WIDTHS_KEPT: usize = 8192;

/// How a list of blocks is being written.
#[derive(Clone)]
pub(super) struct FlowCx {
    /// The default paragraph style.
    pub style: Styled,
    /// Inside a frame that shrinks to fit: styles take `k`.
    pub scaled: bool,
    /// Paragraphs as wide as their text, not the column (for fitting type to a width).
    pub hug: bool,
    /// Known exact available width in points (for Rust-side balanced paragraphs).
    pub width_pt: Option<f64>,
}

/// A height or width that may be fractional (`"1fr"`) or `"auto"`.
pub fn track(t: &matenadar_model::block::Track) -> String {
    match t {
        matenadar_model::block::Track::Length(l) => l.typst(),
        matenadar_model::block::Track::Word(w) => {
            let w = w.trim();
            if w == "auto" || (w.ends_with("fr") && w[..w.len() - 2].parse::<f64>().is_ok()) { w.to_string() } else { "auto".to_string() }
        }
    }
}

impl Gen<'_> {
    pub(super) fn flow(&mut self, blocks: &[Block], style: &Styled, scaled: bool) {
        self.flow_in(blocks, &FlowCx { style: style.clone(), scaled, hug: self.hug, width_pt: None });
    }

    pub(super) fn flow_in(&mut self, blocks: &[Block], cx: &FlowCx) {
        let mut prev_para = false;
        for (i, b) in blocks.iter().enumerate() {
            // Margin notes after a block sit level with it (and stack under
            // each other), so the block gets a marker at its top edge.
            let is_margin = matches!(b, Block::Margin(_));
            let anchor = if !is_margin
                && blocks[i + 1..]
                    .iter()
                    .map_while(|n| if let Block::Margin(m) = n { Some(m) } else { None })
                    .any(|m| m.at.as_deref() != Some("here"))
            {
                self.anchors += 1;
                Some(Arc::<str>::from(format!("mt-a-{}-{}", self.chunk_tag, self.anchors)))
            } else {
                None
            };
            let first = !prev_para;
            self.block(b, cx, first, anchor.as_deref());
            // After the block: flows inside it (a box's) set their own.
            if !is_margin {
                self.flowing.margin_anchor = anchor;
            }
            prev_para = match b {
                Block::P(_) => true,
                Block::Margin(_) | Block::Space(_) => prev_para,
                _ => false,
            };
        }
    }

    fn k(&self, cx: &FlowCx) -> &'static str {
        if cx.scaled { ", k: k" } else { "" }
    }

    fn style_in(&mut self, name: Option<&str>, set: Option<&Style>, cx: &FlowCx) -> Styled {
        match (name, set) {
            (Some(n), s) => self.styled_with(n, s),
            (None, None) => cx.style.clone(),
            // Overrides on the flow's default style: by its name, when it is a named one.
            (None, over) => self.styled_with(cx.style.name.as_deref().unwrap_or(""), over),
        }
    }

    /// The style of a name, or else the flow's.
    fn styled_or(&self, name: Option<&str>, cx: &FlowCx) -> Styled {
        name.map_or_else(|| cx.style.clone(), |n| self.styled(n))
    }

    fn block(&mut self, b: &Block, cx: &FlowCx, first: bool, anchor: Option<&str>) {
        let start = self.out.len();
        let k = self.k(cx);
        if let Some(a) = anchor
            && !matches!(b, Block::P(_) | Block::Box(_))
        {
            // At the block's top edge, outside any inset.
            self.put(format_args!("#metadata(none) <{a}>\n"));
        }
        match b {
            Block::P(p) => {
                self.paragraph(p, cx, first, anchor);
                return;
            }
            Block::H(h) => {
                let name = h.style.clone().or_else(|| {
                    let n = format!("h{}", h.level);
                    self.doc.design.styles.contains_key(&n).then_some(n)
                });
                let st = self.style_in(name.as_deref(), h.set.as_ref(), cx);
                let content = content_of(&h.text, &h.content);
                let title = h.short.clone().unwrap_or_else(|| plain_text(&content));
                self.put(format_args!("#mt-head({}, {}, {}, {st}{k})[", h.level.max(1), h.outline.unwrap_or(true), str_lit(&title)));
                self.label(h.id.as_deref());
                self.inlines(h.id.as_deref(), &content);
                self.raw("]\n");
            }
            Block::Break(x) => {
                let name = x.style.clone().or_else(|| self.doc.design.styles.contains_key("break").then(|| "break".to_string()));
                let st = match &name {
                    Some(n) => self.styled(n).to_string(),
                    None => "(above: 1em, below: 1em, align: \"center\", text: (:))".to_string(),
                };
                self.put(format_args!("#mt-par({st}, first: true{k})[#align(center)["));
                self.label(x.id.as_deref());
                let text = x.text.clone().unwrap_or_else(|| "*  *  *".into());
                self.inlines(None, &[Inline::Plain(text)]);
                self.raw("]]\n");
            }
            Block::Figure(f) => {
                let numbered = self.figure_number(f);
                let path = self.picture(&f.src, f.filter.as_ref());
                if let Some(kind) = f.plate.as_deref() {
                    self.plate(f, kind, path, numbered, cx);
                    self.node(b.id(), b.kind(), start);
                    return;
                }
                let mut args = vec!["width: 100%".to_string()];
                if let Some(w) = &f.w {
                    args[0] = format!("width: {}", w.typst());
                }
                if let Some(h) = &f.h {
                    args.push(format!("height: {}", h.typst()));
                }
                args.push(format!("fit: {}", str_lit(f.fit.as_deref().unwrap_or("contain"))));
                let img = match path {
                    Some(p) if f.crop.is_some() || f.focus.is_some() => super::elements::crop_call(
                        &p,
                        &f.crop.unwrap_or(matenadar_model::element::Crop { x: 0.0, y: 0.0, w: 1.0, h: 1.0 }),
                        Some(f.w.map(|w| w.typst()).unwrap_or_else(|| "100%".into())),
                        f.h.map(|h| h.typst()),
                        f.fit.as_deref().unwrap_or("contain"),
                        f.focus,
                    ),
                    Some(p) => format!("image({}, {})", str_lit(&p), args.join(", ")),
                    None => format!("rect({}, fill: luma(85%))", args.iter().filter(|a| !a.starts_with("fit")).cloned().collect::<Vec<_>>().join(", ")),
                };
                let img = match (&f.radius, &f.stroke) {
                    (None, None) => img,
                    (r, s) => format!(
                        "box(clip: true{}{}, {img})",
                        r.as_ref().map(|r| format!(", radius: {}", radius(r, false))).unwrap_or_default(),
                        s.as_ref().map(|s| format!(", stroke: {}", self.pal.border(s, false))).unwrap_or_default()
                    ),
                };
                let al = align_word(f.align);
                let above = f.space_before.map(|l| l.typst()).unwrap_or_else(|| "0.8em".into());
                let below = f.space_after.map(|l| l.typst()).unwrap_or_else(|| "0.8em".into());
                let body_start = format!("block(above: {above}, below: {below}, breakable: false, width: 100%, align({al}, {{ ");
                let float = matches!(f.float.as_deref(), Some("top") | Some("bottom"));
                if float {
                    self.put(format_args!("#place({}, float: true, clearance: 1em, {body_start}", f.float.as_deref().unwrap_or("top")));
                } else {
                    self.put(format_args!("#{body_start}"));
                }
                self.raw("[");
                self.label(f.id.as_deref());
                if let Some((number, label)) = &numbered {
                    self.figure_marker(f, number, label);
                }
                self.put(format_args!("]; {img}"));
                self.caption(f, numbered.as_ref(), cx, "; ");
                self.raw(if float { " }))\n" } else { " }))\n" });
                if float {
                    self.raw(")\n");
                }
            }
            Block::Box(x) => {
                let mut args = Vec::new();
                args.push(format!("width: {}", x.w.map(|w| w.typst()).unwrap_or_else(|| "100%".into())));
                if let Some(h) = &x.h {
                    args.push(format!("height: {}", track(h)));
                }
                if let Some(f) = &x.fill {
                    args.push(format!("fill: {}", self.pal.fill(f)));
                }
                if let Some(s) = &x.stroke {
                    args.push(format!("stroke: {}", self.pal.border(s, cx.scaled)));
                    if let Some(o) = super::typ::stroke_outset(s, x.stroke_align.as_deref(), cx.scaled) {
                        args.push(format!("outset: {o}"));
                    }
                }
                if let Some(r) = &x.radius {
                    args.push(format!("radius: {}", radius(r, cx.scaled)));
                }
                if let Some(i) = &x.inset {
                    args.push(format!("inset: {}", insets(i, cx.scaled)));
                }
                let breakable = x.breakable.unwrap_or(false);
                args.push(format!("breakable: {breakable}"));
                let above = x.space_before.map(|l| l.typst()).unwrap_or_else(|| "0.8em".into());
                let below = x.space_after.map(|l| l.typst()).unwrap_or_else(|| "0.8em".into());
                let al = align_word(x.align);
                let rot = x.rotate.filter(|r| *r != 0.0);
                let pad = x.margin_left.is_some() || x.margin_right.is_some();
                // Turned or padded, the box sits in a block that keeps its spacing.
                let wrapped = rot.is_some() || pad;
                if !wrapped {
                    args.push(format!("above: {above}"));
                    args.push(format!("below: {below}"));
                }
                let mut open = format!("block({})[#set align(left + top);", args.join(", "));
                let mut close = "]".to_string();
                if let Some(r) = rot {
                    open = format!("rotate({}deg, reflow: false, {open}", num(r));
                    close.push(')');
                }
                open = format!("align({al}, {open}");
                close.push(')');
                if pad {
                    let side = |l: &Option<matenadar_model::Length>| l.map(|l| l.typst()).unwrap_or_else(|| "0pt".into());
                    open = format!("pad(left: {}, right: {}, {open}", side(&x.margin_left), side(&x.margin_right));
                    close.push(')');
                }
                if wrapped {
                    open = format!("block(width: 100%, above: {above}, below: {below}, breakable: {breakable}, {open}");
                    close.push(')');
                }
                self.put(format_args!("#{open}"));
                self.label(x.id.as_deref());
                if let Some(a) = anchor {
                    // At the box's top edge: a marker would otherwise stick to its first line.
                    let top = match &x.inset {
                        Some(matenadar_model::style::Insets::All(l)) => l.typst(),
                        Some(matenadar_model::style::Insets::Sides(sd)) => sd.top.or(sd.y).map(|l| l.typst()).unwrap_or_else(|| "0pt".into()),
                        None => "0pt".into(),
                    };
                    self.put(format_args!("#place(top + left, dy: -{top}, [#metadata(none) <{a}>])"));
                }
                let st = self.styled_or(x.style.as_deref(), cx);
                self.flow(&x.blocks, &st, cx.scaled);
                self.put(format_args!("{close}\n"));
            }
            Block::Table(t) => self.table(t, cx),
            Block::List(l) => {
                let st = self.styled_or(l.style.as_deref(), cx);
                let ordered = l.ordered.unwrap_or(false);
                let marker_span = l.marker_style.as_deref().map(|n| self.span_var(n));
                let shape = l.marker_shape.as_ref().map(|m| {
                    let w = m.w.typst();
                    let h = m.h.map(|h| h.typst()).unwrap_or_else(|| w.clone());
                    let fill = m.fill.as_ref().map(|f| self.pal.fill(f)).unwrap_or_else(|| "none".into());
                    let stroke = m.stroke.as_ref().map(|s| self.pal.border(s, false)).unwrap_or_else(|| "none".into());
                    match m.shape.as_deref() {
                        Some("rect") => format!(
                            "rect(width: {w}, height: {h}, fill: {fill}, stroke: {stroke}{})",
                            m.radius.as_ref().map(|r| format!(", radius: {}", radius(r, false))).unwrap_or_default()
                        ),
                        _ => format!("ellipse(width: {w}, height: {h}, fill: {fill}, stroke: {stroke})"),
                    }
                });
                let dress = |m: String| {
                    let m = match &marker_span {
                        Some(sp) => format!("mt-span({sp}, {m})"),
                        None => m,
                    };
                    match &shape {
                        Some(sh) => format!("mt-marker({sh}, {m})"),
                        None => m,
                    }
                };
                let mut args = Vec::new();
                if ordered {
                    let pattern = str_lit(l.marker.as_deref().unwrap_or("1."));
                    if marker_span.is_some() || shape.is_some() {
                        args.push(format!("numbering: n => {}", dress(format!("numbering({pattern}, n)"))));
                    } else {
                        args.push(format!("numbering: {pattern}"));
                    }
                    if let Some(s) = l.start {
                        args.push(format!("start: {s}"));
                    }
                    if l.marker_align.as_deref() == Some("left") {
                        args.push("number-align: start + top".into());
                    }
                } else {
                    args.push(format!("marker: {}", dress(format!("[{}]", super::escape::escape(l.marker.as_deref().unwrap_or("•")).0))));
                }
                args.push(format!("indent: {}", l.indent.map(|i| i.typst()).unwrap_or_else(|| "0pt".into())));
                args.push(format!("body-indent: {}", l.gap.map(|i| i.typst()).unwrap_or_else(|| "0.5em".into())));
                args.push(format!("spacing: {}", l.spacing.map(|i| i.typst()).unwrap_or_else(|| "0pt".into())));
                self.put(format_args!("#block(width: 100%, above: 0.6em, below: 0.6em)[#set text(..{st}.text);"));
                self.label(l.id.as_deref());
                self.put(format_args!("#{}({}", if ordered { "enum" } else { "list" }, args.join(", ")));
                for item in &l.items {
                    self.raw(", [");
                    match item {
                        ListItem::Text(t) => {
                            self.put(format_args!("#mt-par({st}, first: true{k})["));
                            self.plain(None, 0, t);
                            self.raw("]");
                        }
                        ListItem::Blocks(bs) => self.flow(bs, &st, cx.scaled),
                    }
                    self.raw("]");
                }
                self.raw(")]\n");
            }
            Block::Code(c) => {
                let code = self.doc.design.styles.contains_key("code").then_some("code");
                let st = self.styled_or(c.style.as_deref().or(code), cx);
                let mut args = vec!["width: 100%".to_string()];
                if let Some(f) = &c.fill {
                    args.push(format!("fill: {}", self.pal.fill(f)));
                }
                if let Some(s) = &c.stroke {
                    args.push(format!("stroke: {}", self.pal.border(s, false)));
                }
                if let Some(i) = &c.inset {
                    args.push(format!("inset: {}", insets(i, false)));
                }
                if let Some(r) = &c.radius {
                    args.push(format!("radius: {}", radius(r, false)));
                }
                args.push(format!("breakable: {}", c.breakable.unwrap_or(true)));
                args.push(format!("above: {}", c.space_before.map(|l| l.typst()).unwrap_or_else(|| "0.8em".into())));
                args.push(format!("below: {}", c.space_after.map(|l| l.typst()).unwrap_or_else(|| "0.8em".into())));
                self.put(format_args!("#block({})[", args.join(", ")));
                self.label(c.id.as_deref());
                self.put(format_args!(
                    "#show raw: set text(..{st}.text);#set par(leading: 0pt, spacing: 0pt, justify: false);#raw({}, block: true)]\n",
                    str_lit(&c.text)
                ));
            }
            Block::Canvas(c) => {
                let mut args = vec![format!("width: {}", c.w.map(|w| w.typst()).unwrap_or_else(|| "100%".into()))];
                args.push(format!("height: {}", c.h.as_ref().map(track).unwrap_or_else(|| "auto".into())));
                if let Some(f) = &c.fill {
                    args.push(format!("fill: {}", self.pal.fill(f)));
                }
                if let Some(s) = &c.stroke {
                    args.push(format!("stroke: {}", self.pal.border(s, false)));
                }
                if let Some(r) = &c.radius {
                    args.push(format!("radius: {}", radius(r, false)));
                }
                args.push(format!("clip: {}", c.clip.unwrap_or(false)));
                args.push("breakable: false".into());
                args.push(format!("above: {}", c.space_before.map(|l| l.typst()).unwrap_or_else(|| "0.8em".into())));
                args.push(format!("below: {}", c.space_after.map(|l| l.typst()).unwrap_or_else(|| "0.8em".into())));
                self.put(format_args!("#align({}, block({})[#set align(left + top);", align_word(c.align), args.join(", ")));
                self.label(c.id.as_deref());
                for e in &c.elements {
                    self.element(e, cx.scaled);
                }
                self.raw("])\n");
            }
            Block::Use(u) => {
                let comp = self.doc.design.components.get(&u.component).cloned();
                match comp.map(|c| c.expand(&u.component, &u.props)) {
                    Some(Ok(x)) if self.depth < 8 => {
                        self.depth += 1;
                        if !x.blocks.is_empty() {
                            self.raw("#block(width: 100%)[");
                            self.label(u.id.as_deref());
                            self.flow(&x.blocks, &cx.style, cx.scaled);
                            self.raw("]\n");
                        } else {
                            let w = x.w.map(|w| w.typst()).unwrap_or_else(|| "100%".into());
                            let h = x.h.map(|h| h.typst()).unwrap_or_else(|| "auto".into());
                            self.put(format_args!("#block(width: {w}, height: {h}, breakable: false)["));
                            self.label(u.id.as_deref());
                            for e in &x.elements {
                                self.element(e, cx.scaled);
                            }
                            self.raw("]\n");
                        }
                        self.depth -= 1;
                    }
                    Some(Err(e)) => self.problem(e),
                    _ => self.problem(format!("component \"{}\" is missing or nested too deeply", u.component)),
                }
            }
            Block::PageBreak(p) => {
                let weak = if p.weak == Some(true) { "weak: true" } else { "" };
                let to = match p.to.as_deref() {
                    Some("recto") | Some("odd") => "to: \"odd\"",
                    Some("verso") | Some("even") => "to: \"even\"",
                    _ => "",
                };
                let args: Vec<&str> = [weak, to].into_iter().filter(|a| !a.is_empty()).collect();
                self.put(format_args!("#pagebreak({})\n", args.join(", ")));
            }
            Block::Space(s) => self.put(format_args!("#v({}, weak: {})\n", track(&s.h), s.weak.unwrap_or(true))),
            Block::ColumnBreak(_) => self.raw("#colbreak()\n"),
            Block::Columns(c) => {
                let gutter = c.gutter.map(|g| g.typst()).unwrap_or_else(|| "12pt".into());
                let rule = c.rule.as_ref().map(|r| self.pal.stroke(r, false)).unwrap_or_else(|| "none".into());
                if c.balance == Some(true) {
                    self.raw("#block(width: 100%)[");
                    self.label(c.id.as_deref());
                    self.put(format_args!("#mt-balance({}, {gutter}, {rule}, (", c.count.max(1)));
                    for b in &c.blocks {
                        self.raw("[");
                        self.flow(std::slice::from_ref(b), &cx.style, cx.scaled);
                        self.raw("], ");
                    }
                    self.raw("))]\n");
                } else {
                    self.put(format_args!("#block(width: 100%)[#set columns(gutter: {gutter});#columns({})[", c.count.max(1)));
                    self.label(c.id.as_deref());
                    self.flow(&c.blocks, &cx.style, cx.scaled);
                    self.raw("]]\n");
                }
            }
            Block::Margin(m) => {
                let notes = self.flowing.notes.clone();
                let (side, w, gap, spacing, nst) = match notes.as_deref() {
                    Some(n) => (
                        n.side.clone().unwrap_or_else(|| "outside".into()),
                        n.width.typst(),
                        n.gap.map(|g| g.typst()).unwrap_or_else(|| "12pt".into()),
                        n.spacing.map(|g| g.typst()).unwrap_or_else(|| "6pt".into()),
                        n.style.clone(),
                    ),
                    None => {
                        self.problem("a margin note sits on a master without a note column".into());
                        ("outside".into(), "1in".into(), "12pt".into(), "6pt".into(), None)
                    }
                };
                let name = m.style.clone().or(nst).or_else(|| self.doc.design.styles.contains_key("note").then(|| "note".to_string()));
                let st = self.styled_or(name.as_deref(), cx);
                let anchor_label = self.flowing.margin_anchor.clone();
                let anchor = match (&m.at, anchor_label) {
                    (Some(at), _) if at == "here" => "none".to_string(),
                    (_, Some(l)) => format!("<{l}>"),
                    _ => "none".to_string(),
                };
                let dy = m.dy.map(|d| d.typst()).unwrap_or_else(|| "0pt".into());
                self.put(format_args!("#mt-note({}, {w}, {gap}, {spacing}, {anchor}, {dy})[", str_lit(&side)));
                self.label(m.id.as_deref());
                if !m.blocks.is_empty() {
                    self.flow(&m.blocks, &st, false);
                } else {
                    let content = content_of(&m.text, &m.content);
                    self.put(format_args!("#mt-par({st}, first: true)["));
                    self.inlines(m.id.as_deref(), &content);
                    self.raw("]");
                }
                self.raw("]\n");
            }
            Block::Toc(t) => {
                let depth = t.depth.unwrap_or(1).max(1);
                let styles: Vec<String> = (1..=depth)
                    .map(|lvl| {
                        let name = match &t.style {
                            Some(s) if depth == 1 => s.clone(),
                            Some(s) => format!("{s}-{lvl}"),
                            None => format!("toc-{lvl}"),
                        };
                        let known = self.doc.design.styles.contains_key(&name);
                        self.styled_or(known.then_some(name.as_str()), cx).to_string()
                    })
                    .collect();
                let leader = match &t.leader {
                    Some(l) => format!("[{}]", super::escape::escape(l).0),
                    None => "none".into(),
                };
                self.raw("#block(width: 100%)[");
                self.label(t.id.as_deref());
                self.put(format_args!("#mt-toc({depth}, ({},), {leader})]\n", styles.join(", ")));
            }
            Block::Lof(l) => {
                let name = l.style.clone().or_else(|| ["lof", "toc-1"].into_iter().find(|n| self.doc.design.styles.contains_key(*n)).map(str::to_string));
                let st = self.styled_or(name.as_deref(), cx);
                let leader = match &l.leader {
                    Some(l) => format!("[{}]", super::escape::escape(l).0),
                    None => "none".into(),
                };
                self.raw("#block(width: 100%)[");
                self.label(l.id.as_deref());
                self.put(format_args!("#mt-lof({st}, {leader})]\n"));
            }
            Block::Keep(x) => {
                self.raw("#block(breakable: false, width: 100%)[");
                self.label(x.id.as_deref());
                self.flow(&x.blocks, &cx.style, cx.scaled);
                self.raw("]\n");
            }
            Block::Row(r) => {
                let cols: Vec<matenadar_model::block::Track> = if r.columns.is_empty() {
                    vec![matenadar_model::block::Track::Word("1fr".into()); r.cells.len().max(1)]
                } else {
                    r.columns.clone()
                };
                self.layout_grid(
                    r.id.as_deref(),
                    &cols,
                    &[],
                    r.gutter,
                    None,
                    r.align,
                    r.valign.as_deref(),
                    r.breakable.unwrap_or(false),
                    r.style.as_deref(),
                    r.space_before,
                    r.space_after,
                    &r.cells,
                    cx,
                );
            }
            Block::Grid(g) => {
                let cols: Vec<matenadar_model::block::Track> = if g.columns.is_empty() {
                    vec![matenadar_model::block::Track::Word("1fr".into())]
                } else {
                    g.columns.clone()
                };
                self.layout_grid(
                    g.id.as_deref(),
                    &cols,
                    &g.rows,
                    g.column_gutter.or(g.gutter),
                    g.row_gutter.or(g.gutter),
                    g.align,
                    g.valign.as_deref(),
                    g.breakable.unwrap_or(true),
                    g.style.as_deref(),
                    g.space_before,
                    g.space_after,
                    &g.cells,
                    cx,
                );
            }
            Block::Rule(r) => {
                let stroke = r.stroke.as_ref().map(|s| self.pal.stroke(s, cx.scaled)).unwrap_or_else(|| "0.5pt + luma(60%)".into());
                let width = r.width.map(|l| l.typst()).unwrap_or_else(|| "100%".into());
                let al = align_word(r.align);
                let above = r.space_before.map(|l| l.typst()).unwrap_or_else(|| "0.6em".into());
                let below = r.space_after.map(|l| l.typst()).unwrap_or_else(|| "0.6em".into());
                self.put(format_args!("#block(width: 100%, above: {above}, below: {below}, breakable: false)["));
                self.label(r.id.as_deref());
                self.put(format_args!("#align({al}, line(length: {width}, stroke: {stroke}))]\n"));
            }
            Block::Barcode(bc) => {
                let avail = self.content_width_pt();
                let w = bc.w.map(|l| l.resolve(11.0, avail)).unwrap_or(180.0);
                let h = bc.h.map(|l| l.resolve(11.0, avail)).unwrap_or(56.0);
                let al = align_word(bc.align);
                let above = bc.space_before.map(|l| l.typst()).unwrap_or_else(|| "0.6em".into());
                let below = bc.space_after.map(|l| l.typst()).unwrap_or_else(|| "0.6em".into());
                let body = self.barcode_body(&bc.spec, w, h);
                self.put(format_args!("#block(width: 100%, above: {above}, below: {below}, breakable: false)["));
                self.label(bc.id.as_deref());
                self.put(format_args!("#align({al}, {body})]\n"));
            }
            Block::Chart(ch) => {
                let avail = self.content_width_pt();
                let default_h = if ch.spec.kind.eq_ignore_ascii_case("sparkline") { 28.0 } else { 170.0 };
                let w = ch.w.map(|l| l.resolve(11.0, avail)).unwrap_or(avail);
                let h = ch.h.map(|l| l.resolve(11.0, avail)).unwrap_or(default_h);
                let al = align_word(ch.align);
                let above = ch.space_before.map(|l| l.typst()).unwrap_or_else(|| "0.6em".into());
                let below = ch.space_after.map(|l| l.typst()).unwrap_or_else(|| "0.6em".into());
                let body = self.chart_body(&ch.spec, w, h);
                self.put(format_args!("#block(width: 100%, above: {above}, below: {below}, breakable: false)["));
                self.label(ch.id.as_deref());
                self.put(format_args!("#align({al}, {body})]\n"));
            }
        }
        self.node(b.id(), b.kind(), start);
    }

    fn content_width_pt(&self) -> f64 {
        let Some(m) = self.flowing.master.as_ref() else { return 360.0 };
        let g = super::PageGeom::of(m);
        (g.w - g.margins[2] - g.margins[3]).max(72.0)
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_grid(
        &mut self,
        id: Option<&str>,
        columns: &[matenadar_model::block::Track],
        rows: &[matenadar_model::block::Track],
        col_gutter: Option<matenadar_model::Length>,
        row_gutter: Option<matenadar_model::Length>,
        align: Option<Align>,
        valign: Option<&str>,
        breakable: bool,
        style: Option<&str>,
        space_before: Option<matenadar_model::Length>,
        space_after: Option<matenadar_model::Length>,
        cells: &[matenadar_model::block::LayoutCell],
        cx: &FlowCx,
    ) {
        let st = self.styled_or(style, cx);
        let cols: Vec<String> = columns.iter().map(track).collect();
        let mut gargs = vec![format!("columns: ({},)", cols.join(", "))];
        if !rows.is_empty() {
            let rs: Vec<String> = rows.iter().map(track).collect();
            gargs.push(format!("rows: ({},)", rs.join(", ")));
        }
        if let Some(cg) = col_gutter {
            gargs.push(format!("column-gutter: {}", cg.typst()));
        }
        if let Some(rg) = row_gutter {
            gargs.push(format!("row-gutter: {}", rg.typst()));
        }
        let h_al = align_word(align);
        let v_al = valign_word(valign);
        gargs.push(format!("align: {h_al} + {v_al}"));

        let above = space_before.map(|l| l.typst()).unwrap_or_else(|| "0pt".into());
        let below = space_after.map(|l| l.typst()).unwrap_or_else(|| "0pt".into());
        self.put(format_args!("#block(width: 100%, breakable: {breakable}, above: {above}, below: {below})["));
        self.label(id);
        self.put(format_args!("#grid({}", gargs.join(", ")));

        let auto_cols: Vec<bool> = columns
            .iter()
            .map(|c| matches!(c, matenadar_model::block::Track::Word(w) if w.trim() == "auto"))
            .collect();
        let ncols = columns.len().max(1);
        let mut col_cursor = 0usize;

        for cell in cells {
            let span = cell.colspan.unwrap_or(1).max(1) as usize;
            let col_idx = col_cursor % ncols;
            let hug = (col_idx..(col_idx + span).min(ncols)).all(|i| auto_cols.get(i).copied().unwrap_or(false));
            col_cursor += span;

            self.raw(", ");
            let cell_start = self.out.len();
            let mut cargs = Vec::new();
            if let Some(n) = cell.colspan {
                cargs.push(format!("colspan: {n}"));
            }
            if let Some(n) = cell.rowspan {
                cargs.push(format!("rowspan: {n}"));
            }
            if cell.align.is_some() || cell.valign.is_some() {
                let ca = align_word(cell.align.or(align));
                let cv = valign_word(cell.valign.as_deref().or(valign));
                cargs.push(format!("align: {ca} + {cv}"));
            }
            let use_box = cell.radius.is_some();
            if !use_box {
                if let Some(f) = &cell.fill {
                    cargs.push(format!("fill: {}", self.pal.fill(f)));
                }
                if let Some(s) = &cell.stroke {
                    cargs.push(format!("stroke: {}", self.pal.border(s, cx.scaled)));
                }
                if let Some(i) = &cell.inset {
                    cargs.push(format!("inset: {}", insets(i, cx.scaled)));
                }
            } else {
                cargs.push("inset: 0pt".into());
            }
            let cst = cell.style.as_deref().map_or_else(|| st.clone(), |n| self.styled(n));
            self.put(format_args!("grid.cell({})[", cargs.join(", ")));
            if use_box {
                let mut bargs = vec!["width: 100%".to_string()];
                if let Some(f) = &cell.fill {
                    bargs.push(format!("fill: {}", self.pal.fill(f)));
                }
                if let Some(s) = &cell.stroke {
                    bargs.push(format!("stroke: {}", self.pal.border(s, cx.scaled)));
                }
                if let Some(r) = &cell.radius {
                    bargs.push(format!("radius: {}", radius(r, cx.scaled)));
                }
                if let Some(i) = &cell.inset {
                    bargs.push(format!("inset: {}", insets(i, cx.scaled)));
                }
                self.put(format_args!("#block({})[", bargs.join(", ")));
            }
            self.label(cell.id.as_deref());
            let outer = std::mem::replace(&mut self.hug, hug);
            self.flow(&cell.blocks, &cst, cx.scaled);
            self.hug = outer;
            if use_box {
                self.raw("]");
            }
            self.raw("]");
            self.node(cell.id.as_deref(), "cell", cell_start);
        }
        self.raw(")]\n");
    }

    /// A figure's caption (after `sep`, in code mode), with its label and
    /// number when it is numbered.
    fn caption(&mut self, f: &matenadar_model::block::Figure, numbered: Option<&(String, String)>, cx: &FlowCx, sep: &str) {
        let caption = content_of(&f.caption, &f.caption_content);
        if caption.is_empty() && numbered.is_none() {
            return;
        }
        let k = self.k(cx);
        let known = self.doc.design.styles.contains_key("caption").then_some("caption");
        let st = self.styled_or(f.caption_style.as_deref().or(known), cx);
        self.put(format_args!("{sep}mt-par({st}, first: true{k})["));
        if let Some((_, label)) = numbered {
            let figs = self.doc.design.figures.clone().unwrap_or_default();
            let text = super::escape::escape(label).0;
            match &figs.span {
                Some(span) => {
                    let var = self.span_var(span);
                    self.put(format_args!("#mt-span({var}, [{text}])"));
                }
                None => self.raw(&text),
            }
            if !caption.is_empty() {
                self.raw(&super::escape::escape(figs.separator.as_deref().unwrap_or(". ")).0);
            }
        }
        self.inlines(None, &caption);
        self.raw("]");
    }

    /// A plate: a figure that takes half a page or a whole one, floated so
    /// the text runs on past it. A full-bleed plate covers the page to its
    /// bleed and hides the master's elements there.
    fn plate(&mut self, f: &matenadar_model::block::Figure, kind: &str, path: Option<String>, numbered: Option<(String, String)>, cx: &FlowCx) {
        let full = matenadar_model::element::Crop { x: 0.0, y: 0.0, w: 1.0, h: 1.0 };
        let fit = f.fit.as_deref().unwrap_or(if kind == "bleed" { "cover" } else { "contain" });
        let crop = f.crop.unwrap_or(full);
        let picture = match &path {
            Some(p) if f.crop.is_some() || f.focus.is_some() => {
                super::elements::crop_call(p, &crop, Some("100%".into()), Some("100%".into()), fit, f.focus)
            }
            Some(p) => format!("image({}, width: 100%, height: 100%, fit: {})", str_lit(p), str_lit(fit)),
            None => "rect(width: 100%, height: 100%, fill: luma(85%))".into(),
        };
        // A half plate sits at the foot of the page unless asked otherwise,
        // which keeps it from floating above a chapter's title.
        let at = match (kind, f.float.as_deref()) {
            (_, Some("top")) => "top",
            ("half", _) | (_, Some("bottom")) => "bottom",
            _ => "top",
        };
        let height = if kind == "half" { "50%" } else { "100%" };
        self.put(format_args!("#place({at}, float: true, scope: \"parent\", clearance: 1em, block(width: 100%, height: {height}, breakable: false, {{ ["));
        self.label(f.id.as_deref());
        if let Some((number, label)) = &numbered {
            self.figure_marker(f, number, label);
        }
        if kind == "bleed" {
            self.raw("#metadata((\"all\",)) <mt-hide>");
        }
        self.raw("]; ");
        if kind == "bleed" {
            let m = self.flowing.master.clone().unwrap_or_default();
            let g = super::PageGeom::of(&m);
            let b = m.bleed.and_then(|b| b.pt()).unwrap_or(0.0);
            let [top, _, a, c] = g.margins;
            // The page's left margin and bleed: a recto's left edge is the spine.
            let left = if g.mirrored { format!("if recto {{ {}pt }} else {{ {}pt }}", num(a), num(c)) } else { format!("{}pt", num(a)) };
            self.put(format_args!(
                "context {{ let recto = calc.odd(here().page()); let ml = {left}; let bl = if recto {{ 0pt }} else {{ {b}pt }}; place(top + left, dx: -ml - bl, dy: -{top}pt - {b}pt, box(width: {w}pt, height: {h}pt, clip: true, {picture})) }}",
                b = num(b),
                top = num(top),
                w = num(g.w + b),
                h = num(g.h + 2.0 * b),
            ));
            let has_caption = f.caption.is_some() || !f.caption_content.is_empty();
            if has_caption {
                self.raw("; place(bottom + left, block(width: 100%, inset: (x: 8pt, y: 6pt), fill: white.transparentize(12%), {");
                self.caption(f, numbered.as_ref(), cx, "");
                self.raw("}))");
            }
        } else if let (Some(p), "contain") = (&path, fit) {
            // The whole picture, as large as it fits, its caption under it.
            let draw = if f.crop.is_some() {
                format!("(w, h) => {}", super::elements::crop_call(p, &crop, Some("w".into()), Some("h".into()), "stretch", None))
            } else {
                format!("(w, h) => image({}, width: w, height: h, fit: \"stretch\")", str_lit(p))
            };
            let caption = self.capture(|g| g.caption(f, numbered.as_ref(), cx, ""));
            let caption = if caption.is_empty() { "none".to_string() } else { caption };
            self.emit(&format!("mt-plate({}, ({}, {}, {}, {}), {draw}, {caption}, 0.6em)", str_lit(p), num(crop.x), num(crop.y), num(crop.w), num(crop.h)));
        } else {
            self.put(format_args!("grid(columns: 100%, rows: (1fr, auto), row-gutter: 0.6em, align(center + horizon, {picture}), {{"));
            self.caption(f, numbered.as_ref(), cx, "");
            self.raw("})");
        }
        self.raw(" }))\n");
    }

    fn paragraph(&mut self, p: &Para, cx: &FlowCx, first: bool, anchor: Option<&str>) {
        let start = self.out.len();
        let names = self.names.clone();
        let own = p.style.as_deref().map(|n| names.style(n));
        let st = self.style_in(p.style.as_deref(), p.set.as_ref(), cx);
        if own.is_some_and(|s| s.page_break_before == Some(true)) {
            self.raw("#pagebreak(weak: true)\n");
        }
        let k = self.k(cx);
        // A drop cap needs plain text it can split into words.
        let drop = own.is_some_and(|s| s.drop_cap.is_some()) || p.set.as_ref().is_some_and(|s| s.drop_cap.is_some());
        let words = Words::of(&p.text, &p.content);
        // Whose words these are: the paragraph's, or (in a text frame) the frame's from `base` on.
        let owner = p.id.as_deref().and_then(|id| self.owners.get(id)).cloned();
        let (node, base, labelled) = match &owner {
            Some((n, b, l)) => (Some(n.as_str()), *b, *l),
            None => (p.id.as_deref(), 0, true),
        };
        let id = p.id.as_deref().filter(|_| labelled);
        if drop && let Some(text) = words.plain().filter(|t| !t.trim().is_empty()) {
            let lead = text.len() - text.trim_start().len();
            let mut chars = text.trim_start().chars();
            let mut cap: String = chars.next().map(String::from).unwrap_or_default();
            // An opening quote goes with the cap.
            if matches!(cap.as_str(), "“" | "\"" | "‘" | "'" | "«") {
                cap.extend(chars.next());
            }
            let rest = chars.as_str();
            // The cap and the words as markup, so that every letter is the
            // paragraph's (for the caret); `mt-drop` sets the words around the cap.
            self.put(format_args!("#mt-drop({st}, first: {first}{k}, ["));
            let mut at = base + lead;
            self.plain(node, at, &cap);
            at += cap.len();
            self.raw("], (");
            // Each word with the space after it, so that spaces are the paragraph's too.
            for spaced in rest.split_inclusive(' ').chain((rest.is_empty() || rest.ends_with(' ')).then_some("")) {
                self.raw("[");
                self.plain(node, at, spaced);
                self.raw("], ");
                at += spaced.len();
            }
            self.raw("))");
            if let Some(id) = id.filter(|id| self.labels && label_safe(id)) {
                self.marker(id);
            }
            self.raw("\n");
            self.node(id, "p", start);
            return;
        }
        if let Some(a) = anchor {
            // At the paragraph's top edge, where CSS would put a note beside it.
            self.put(format_args!("#metadata(none) <{a}>\n"));
        }
        // What the paragraph is set in, for what is acted on here.
        let resolved: Arc<Style> = match (own, &p.set) {
            (Some(own), None) => own.clone(),
            (None, Some(over)) => Arc::new(cx.style.style.with(over)),
            _ => st.style.clone(),
        };
        let nbsp_rel = if resolved.wrap.as_deref() == Some("pretty") { last_space(words) } else { None };
        let balanced = self.precomputed_balanced_width(&resolved, words, nbsp_rel, cx);
        self.put(format_args!("#mt-par({st}, first: {first}{k}{}", if cx.hug { ", w: auto" } else { "" }));
        if let Some(bw) = balanced {
            self.put(format_args!(", bw: {}pt", num(bw)));
        }
        self.raw(")[");
        self.label(id);
        self.nbsp_at = nbsp_rel.map(|n| n + base);
        // Typst hyphenates justified text unless told otherwise.
        self.hyphenating = resolved.text.hyphenate.unwrap_or(resolved.align == Some(Align::Justify));
        self.words_at(node, base, words);
        self.hyphenating = false;
        self.nbsp_at = None;
        self.raw("]\n");
        self.node(id, "p", start);
    }

    /// Computes a balanced paragraph's block width in Rust when the container width,
    /// font, and inline runs are statically known, skipping Typst's `mt-balanced`
    /// `layout()` + multi-pass `measure()` probes.
    fn precomputed_balanced_width(
        &mut self,
        resolved: &Style,
        words: Words,
        nbsp_rel: Option<usize>,
        cx: &FlowCx,
    ) -> Option<f64> {
        use matenadar_model::Length;
        use matenadar_model::style::Case;

        if resolved.balance != Some(true) || cx.scaled || cx.hug {
            return None;
        }
        let outer_w = cx.width_pt?;
        if matches!(resolved.align, Some(Align::Justify | Align::Outside | Align::Inside)) {
            return None;
        }
        if resolved.text.hyphenate == Some(true)
            || resolved.linebreaks.as_deref() == Some("optimized")
            || resolved.drop_cap.is_some()
            || resolved.text.stretch.is_some()
            || resolved.text.word_spacing.is_some()
            || matches!(resolved.text.case, Some(Case::SmallCaps | Case::AllSmallCaps))
        {
            return None;
        }
        let base_size = resolved.text.size.map_or(11.0, |l| super::font_size(l).resolve(11.0, 0.0));
        if resolved.indent.is_some_and(|l| l.resolve(base_size, outer_w).abs() > 1e-6)
            || resolved.hanging.is_some_and(|l| l.resolve(base_size, outer_w).abs() > 1e-6)
        {
            return None;
        }
        // Reject percentage paragraph insets (uncommon); handle fixed/em margins and insets.
        let (il, ir) = match &resolved.inset {
            None => (0.0, 0.0),
            Some(ins) => {
                let has_pct = match ins {
                    matenadar_model::style::Insets::All(l) => matches!(l, Length::Pct(_)),
                    matenadar_model::style::Insets::Sides(s) => {
                        matches!(s.left, Some(Length::Pct(_)))
                            || matches!(s.right, Some(Length::Pct(_)))
                            || matches!(s.x, Some(Length::Pct(_)))
                    }
                };
                if has_pct {
                    return None;
                }
                let (_, ir, _, il) = super::typ::insets_pt(Some(ins), base_size);
                (il, ir)
            }
        };
        let ml = resolved.margin_left.map(|l| l.resolve(base_size, 0.0)).unwrap_or(0.0);
        let mr = resolved.margin_right.map(|l| l.resolve(base_size, 0.0)).unwrap_or(0.0);
        let avail_w = outer_w - il - ir - ml - mr;
        if avail_w <= 1.0 {
            return None;
        }

        // Fast check that all inlines are plain text, line breaks, or simple styled runs,
        // and build a cache key ignoring non-layout properties (color/outline/fill).
        let mut cache_parts: Vec<u128> = Vec::with_capacity(8);
        cache_parts.push(avail_w.to_bits() as u128);
        cache_parts.push(nbsp_rel.map(|n| n as u128 + 1).unwrap_or(0));

        // Resolve font + text params for each run.
        struct RunMeta {
            /// The font, and its number among the session's.
            font: typst::text::Font,
            font_index: usize,
            size_pt: f64,
            tracking_pt: f64,
            features: Vec<String>,
            variations: Vec<([u8; 4], f32)>,
            case: Option<Case>,
        }
        let resolve_run_meta = |t: &matenadar_model::style::TextStyle| -> Option<RunMeta> {
            if t.stretch.is_some()
                || t.word_spacing.is_some()
                || matches!(t.case, Some(Case::SmallCaps | Case::AllSmallCaps))
            {
                return None;
            }
            let fams = {
                let f = self.families(t);
                if f.is_empty() { self.families(&self.names.base.style.text) } else { f }
            };
            let weight = t.weight.as_ref().map(crate::glyphs::weight_number).unwrap_or(400);
            let italic = t.italic.unwrap_or(false);
            let (font_index, font) = fams.iter().find_map(|f| self.fonts.find(f, weight, italic))?;
            let size_pt = t.size.map_or(base_size, |l| super::font_size(l).resolve(base_size, 0.0));
            let tracking_pt = t.tracking.map(|l| l.resolve(size_pt, 0.0)).unwrap_or(0.0);
            let mut features = t.features.clone().unwrap_or_default();
            if t.ligatures == Some(false) || (t.ligatures.is_none() && tracking_pt != 0.0) {
                features.push("-liga".into());
                features.push("-clig".into());
            }
            let variations: Vec<([u8; 4], f32)> = t
                .variations
                .as_ref()
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, &v)| {
                            let b: [u8; 4] = k.as_bytes().try_into().ok()?;
                            Some((b, v as f32))
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(RunMeta { font, font_index, size_pt, tracking_pt, features, variations, case: t.case })
        };

        let meta_hash = |m: &RunMeta| -> u128 {
            let var_bits: Vec<([u8; 4], u32)> = m.variations.iter().map(|&(t, v)| (t, v.to_bits())).collect();
            typst::utils::hash128(&(
                m.font_index,
                m.size_pt.to_bits(),
                m.tracking_pt.to_bits(),
                &m.features,
                var_bits,
                m.case.map(|c| c as u8),
            ))
        };

        let base_meta = resolve_run_meta(&resolved.text)?;
        let base_meta_hash = meta_hash(&base_meta);
        let mut owned_runs: Vec<(Option<RunMeta>, &str, usize)> = Vec::new();
        let mut at = 0usize;
        let content = match words {
            Words::Text(s) => {
                cache_parts.push(typst::utils::hash128(&("p", s, base_meta_hash)));
                owned_runs.push((None, s, at));
                &[]
            }
            Words::Runs(content) => content,
        };
        for item in content {
            match item {
                Inline::Plain(s) => {
                    cache_parts.push(typst::utils::hash128(&("p", s, base_meta_hash)));
                    owned_runs.push((None, s.as_str(), at));
                    at += s.len();
                }
                Inline::Break(_) => {
                    cache_parts.push(1);
                    owned_runs.push((None, "\n", at));
                }
                Inline::Run(r) => {
                    if r.sup || r.sub || r.nobreak || r.mark.is_some() {
                        return None;
                    }
                    let mut rt = resolved.text.clone();
                    if let Some(sp) = r.span.as_deref().and_then(|n| self.doc.design.spans.get(n)) {
                        rt = rt.with(sp);
                    }
                    rt = rt.with(&r.set);
                    if r.em {
                        rt.italic = Some(!rt.italic.unwrap_or(false));
                    }
                    if r.strong {
                        rt.weight = Some(serde_json::Value::String("bold".into()));
                    }
                    let meta = resolve_run_meta(&rt)?;
                    cache_parts.push(typst::utils::hash128(&("r", &r.text, meta_hash(&meta))));
                    owned_runs.push((Some(meta), r.text.as_str(), at));
                    at += r.text.len();
                }
                _ => return None,
            }
        }

        let cache_key = typst::utils::hash128(&cache_parts);
        let widths = self.widths.clone();
        if let Some(&known) = widths.lock().expect("balanced widths").get(&cache_key) {
            return known;
        }
        let found = |width: Option<f64>| {
            let mut widths = widths.lock().expect("balanced widths");
            if widths.len() >= WIDTHS_KEPT {
                widths.clear();
            }
            widths.insert(cache_key, width);
            width
        };

        // Build hard-lines split by `\n` and `Inline::Break`.
        let mut hard_lines: Vec<Vec<crate::glyphs::BalanceRun<'_>>> = vec![Vec::new()];
        for (meta_opt, raw_text, start_at) in &owned_runs {
            if *raw_text == "\n" && meta_opt.is_none() {
                hard_lines.push(Vec::new());
                continue;
            }
            let meta = meta_opt.as_ref().unwrap_or(&base_meta);
            let mut off = *start_at;
            for (pi, part) in raw_text.split('\n').enumerate() {
                if pi > 0 {
                    hard_lines.push(Vec::new());
                    off += 1;
                }
                if part.is_empty() {
                    continue;
                }
                let mut nbsp_offsets = Vec::new();
                if let Some(n) = nbsp_rel
                    && n >= off
                    && n < off + part.len()
                    && part.as_bytes()[n - off] == b' '
                {
                    nbsp_offsets.push(n - off);
                }
                let text = match meta.case {
                    Some(Case::Upper) => {
                        let up = part.to_uppercase();
                        if !nbsp_offsets.is_empty() && up.len() != part.len() {
                            return found(None);
                        }
                        up
                    }
                    Some(Case::Lower) => {
                        let lo = part.to_lowercase();
                        if !nbsp_offsets.is_empty() && lo.len() != part.len() {
                            return found(None);
                        }
                        lo
                    }
                    _ => part.to_string(),
                };
                hard_lines.last_mut().unwrap().push(crate::glyphs::BalanceRun {
                    text,
                    font: &meta.font,
                    size_pt: meta.size_pt,
                    tracking_pt: meta.tracking_pt,
                    features: meta.features.clone(),
                    variations: meta.variations.clone(),
                    nbsp_offsets,
                });
                off += part.len();
            }
        }

        found(crate::glyphs::balanced_width(&hard_lines, avail_w))
    }

    fn table(&mut self, t: &matenadar_model::block::Table, cx: &FlowCx) {
        let st = self.styled_or(t.style.as_deref(), cx);
        let hst = t.header_style.as_deref().map_or_else(|| st.clone(), |n| self.styled(n));
        let cols: Vec<String> = t
            .columns
            .iter()
            .map(|c| match c {
                matenadar_model::block::Track::Length(l) => l.typst(),
                matenadar_model::block::Track::Word(w) => w.clone(),
            })
            .collect();
        let hn = t.header.len();
        let stroke = match (&t.rules, &t.stroke) {
            (Some(r), _) => {
                let st = |s: &Option<matenadar_model::style::Stroke>| s.as_ref().map(|s| self.pal.stroke(s, false)).unwrap_or_else(|| "none".into());
                let last = hn + t.rows.len();
                format!(
                    "(x, y) => (top: if y == 0 {{ {} }} else if y == {hn} {{ {} }} else if y > {hn} {{ {} }} else {{ none }}, bottom: if y + 1 == {last} {{ {} }} else {{ none }}, left: if x > 0 {{ {} }} else {{ none }})",
                    st(&r.top),
                    st(&r.header),
                    st(&r.rows),
                    st(&r.bottom),
                    st(&r.columns)
                )
            }
            (None, None) => "0.5pt + luma(60%)".to_string(),
            (None, Some(v)) => match serde_json::from_value::<matenadar_model::style::Border>(v.clone()) {
                Ok(b) => self.pal.border(&b, false),
                Err(_) => "none".into(),
            },
        };
        let hf = t.header_fill.as_ref().map(|f| self.pal.fill(f)).unwrap_or_else(|| "none".into());
        let zf = t.zebra.as_ref().map(|f| self.pal.fill(f)).unwrap_or_else(|| "none".into());
        let aligns: Vec<&str> = t.align.iter().map(|a| match a {
            Align::Right => "right",
            Align::Center => "center",
            _ => "left",
        }).collect();
        let v = match t.valign.as_deref() {
            Some("middle") | Some("center") => "horizon",
            Some("bottom") => "bottom",
            _ => "top",
        };
        // Always both axes, so an alignment around the table can't leak into its cells.
        let align = if aligns.is_empty() { format!("left + {v}") } else { format!("(x, y) => ({},).at(x, default: left) + {v}", aligns.join(", ")) };
        let row_gap = t.row_gap.map(|g| format!(", row-gutter: {}", g.typst())).unwrap_or_default();
        let inset = t.inset.as_ref().map(|i| insets(i, false)).unwrap_or_else(|| "(x: 4pt, y: 3pt)".into());
        self.put(format_args!(
            "#block(width: 100%, breakable: {}, above: {}, below: {})[",
            t.breakable.unwrap_or(true),
            t.space_before.map(|l| l.typst()).unwrap_or_else(|| "0.8em".into()),
            t.space_after.map(|l| l.typst()).unwrap_or_else(|| "0.8em".into())
        ));
        self.label(t.id.as_deref());
        self.put(format_args!(
            "#table(columns: ({},), stroke: {stroke}, inset: {inset}, align: {align}{row_gap}, fill: (x, y) => if y < {hn} {{ {hf} }} else if calc.odd(y - {hn}) {{ {zf} }} else {{ none }}",
            cols.join(", ")
        ));
        // Paragraphs in `auto` columns hug their text, so the column fits it.
        let auto: Vec<bool> = t
            .columns
            .iter()
            .map(|c| matches!(c, matenadar_model::block::Track::Word(w) if w.trim() == "auto"))
            .collect();
        let row_hugs = |row: &[Cell]| {
            let mut col = 0;
            row.iter()
                .map(|c| {
                    let span = match c {
                        Cell::Full(f) => f.colspan.unwrap_or(1).max(1) as usize,
                        Cell::Text(_) => 1,
                    };
                    let hug = (col..col + span).all(|i| auto.get(i).copied().unwrap_or(false));
                    col += span;
                    hug
                })
                .collect::<Vec<_>>()
        };
        if hn > 0 {
            self.put(format_args!(", table.header(repeat: {}", t.repeat_header.unwrap_or(true)));
            for row in &t.header {
                for (cell, hug) in row.iter().zip(row_hugs(row)) {
                    self.raw(", ");
                    self.cell(cell, &hst, cx, hug);
                }
            }
            self.raw(")");
        }
        for row in &t.rows {
            for (cell, hug) in row.iter().zip(row_hugs(row)) {
                self.raw(", ");
                self.cell(cell, &st, cx, hug);
            }
        }
        self.raw(")]\n");
    }

    fn cell(&mut self, cell: &Cell, st: &Styled, cx: &FlowCx, hug: bool) {
        match cell {
            Cell::Text(t) => {
                self.put(format_args!("mt-par({st}, first: true, w: auto)["));
                self.plain(None, 0, t);
                self.raw("]");
            }
            Cell::Full(c) => {
                let mut args = Vec::new();
                if let Some(n) = c.colspan {
                    args.push(format!("colspan: {n}"));
                }
                if let Some(n) = c.rowspan {
                    args.push(format!("rowspan: {n}"));
                }
                if let Some(f) = &c.fill {
                    args.push(format!("fill: {}", self.pal.fill(f)));
                }
                if let Some(a) = c.align {
                    args.push(format!("align: {}", align_word(Some(a))));
                }
                let cst = match (&c.style, &c.set) {
                    (None, None) => st.clone(),
                    (name, set) => self.styled_with(name.as_deref().or(st.name.as_deref()).unwrap_or(""), set.as_ref()),
                };
                self.put(format_args!("table.cell({})[", args.join(", ")));
                if !c.blocks.is_empty() {
                    let outer = std::mem::replace(&mut self.hug, hug);
                    self.flow(&c.blocks, &cst, cx.scaled);
                    self.hug = outer;
                } else {
                    let content = content_of(&c.text, &c.content);
                    self.put(format_args!("#mt-par({cst}, first: true, w: auto)["));
                    self.inlines(None, &content);
                    self.raw("]");
                }
                self.raw("]");
            }
        }
    }
}

/// The plain-text offset of the space before a paragraph's last word, so the
/// last two words stay on one line.
fn last_space(words: Words) -> Option<usize> {
    let text = words.text();
    let end = text.trim_end().len();
    let word_start = text[..end].rfind(|c: char| c.is_whitespace())?;
    let before = text[..word_start].trim_end();
    // Only when there is a word before it on the same line of text.
    if before.is_empty() || before.ends_with('\n') || text.as_bytes()[word_start] != b' ' {
        return None;
    }
    Some(word_start)
}

pub fn align_word(a: Option<Align>) -> &'static str {
    match a {
        Some(Align::Right) => "right",
        Some(Align::Center) => "center",
        _ => "left",
    }
}

pub fn valign_word(v: Option<&str>) -> &'static str {
    match v {
        Some("middle") | Some("center") => "horizon",
        Some("bottom") => "bottom",
        _ => "top",
    }
}
