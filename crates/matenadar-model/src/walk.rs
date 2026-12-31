//! Visiting every block, element and inline of a document, with its path.

use crate::block::{Block, Cell, Inline, ListItem};
use crate::element::Element;
use crate::style::Design;
use crate::{Document, Item};

pub enum Node<'a> {
    Item(&'a Item),
    Block(&'a Block),
    Element(&'a Element),
    Inline(&'a Inline),
}

/// Calls `f` for every node, with a path such as `content[2].flow[5]`.
pub fn walk<'a>(doc: &'a Document, f: &mut dyn FnMut(&str, Node<'a>)) {
    walk_from(&String::new(), doc, f);
}

/// Calls `f` for every node, in the order of [`walk`], without writing the
/// paths (which take longer than the visit itself).
pub fn visit<'a>(doc: &'a Document, f: &mut dyn FnMut(Node<'a>)) {
    walk_from(&NoPath, doc, &mut |_, n| f(n));
}

/// The part of [`visit`] in the design: its masters' elements.
pub fn visit_masters<'a>(design: &'a Design, f: &mut dyn FnMut(Node<'a>)) {
    masters_from(&NoPath, design, &mut |_, n| f(n));
}

/// The part of [`visit`] in one item of the content.
pub fn visit_item<'a>(item: &'a Item, f: &mut dyn FnMut(Node<'a>)) {
    item_from(&NoPath, item, &mut |_, n| f(n));
}

/// [`visit`] for a list of blocks.
pub fn visit_blocks<'a>(list: &'a [Block], f: &mut dyn FnMut(Node<'a>)) {
    blocks_from(&NoPath, list, &mut |_, n| f(n));
}

pub fn blocks<'a>(path: &str, list: &'a [Block], f: &mut dyn FnMut(&str, Node<'a>)) {
    blocks_from(&path.to_string(), list, f);
}

pub fn block<'a>(path: &str, b: &'a Block, f: &mut dyn FnMut(&str, Node<'a>)) {
    block_from(&path.to_string(), b, f);
}

pub fn element<'a>(path: &str, e: &'a Element, f: &mut dyn FnMut(&str, Node<'a>)) {
    element_from(&path.to_string(), e, f);
}

pub fn inlines<'a>(path: &str, list: &'a [Inline], f: &mut dyn FnMut(&str, Node<'a>)) {
    inlines_from(&path.to_string(), list, f);
}

/// How a walk keeps track of where it is: as text, or not at all.
trait Path {
    fn then(&self, part: std::fmt::Arguments) -> Self;
    fn text(&self) -> &str;
}

impl Path for String {
    fn then(&self, part: std::fmt::Arguments) -> Self {
        format!("{self}{part}")
    }
    fn text(&self) -> &str {
        self
    }
}

struct NoPath;

impl Path for NoPath {
    #[inline(always)]
    fn then(&self, _: std::fmt::Arguments) -> Self {
        NoPath
    }
    #[inline(always)]
    fn text(&self) -> &str {
        ""
    }
}

fn walk_from<'a, P: Path>(root: &P, doc: &'a Document, f: &mut dyn FnMut(&str, Node<'a>)) {
    masters_from(root, &doc.design, f);
    for (i, item) in doc.content.iter().enumerate() {
        item_from(&root.then(format_args!("content[{i}]")), item, f);
    }
}

fn masters_from<'a, P: Path>(root: &P, design: &'a Design, f: &mut dyn FnMut(&str, Node<'a>)) {
    for (i, m) in design.masters.iter() {
        for (j, e) in m.background.iter().enumerate() {
            element_from(&root.then(format_args!("design.masters.{i}.background[{j}]")), e, f);
        }
        for (j, e) in m.foreground.iter().enumerate() {
            element_from(&root.then(format_args!("design.masters.{i}.foreground[{j}]")), e, f);
        }
    }
}

fn item_from<'a, P: Path>(path: &P, item: &'a Item, f: &mut dyn FnMut(&str, Node<'a>)) {
    f(path.text(), Node::Item(item));
    match item {
        Item::Section(s) => blocks_from(&path.then(format_args!(".flow")), &s.flow, f),
        Item::Page(p) => {
            for (j, e) in p.elements.iter().enumerate() {
                element_from(&path.then(format_args!(".elements[{j}]")), e, f);
            }
        }
        Item::Spread(s) => {
            for (side, sp) in [("left", &s.left), ("right", &s.right)] {
                for (j, e) in sp.elements.iter().enumerate() {
                    element_from(&path.then(format_args!(".{side}.elements[{j}]")), e, f);
                }
            }
        }
    }
}

fn blocks_from<'a, P: Path>(path: &P, list: &'a [Block], f: &mut dyn FnMut(&str, Node<'a>)) {
    for (i, b) in list.iter().enumerate() {
        block_from(&path.then(format_args!("[{i}]")), b, f);
    }
}

fn block_from<'a, P: Path>(path: &P, b: &'a Block, f: &mut dyn FnMut(&str, Node<'a>)) {
    f(path.text(), Node::Block(b));
    match b {
        Block::P(p) => inlines_from(&path.then(format_args!(".content")), &p.content, f),
        Block::H(h) => inlines_from(&path.then(format_args!(".content")), &h.content, f),
        Block::Figure(fig) => inlines_from(&path.then(format_args!(".caption_content")), &fig.caption_content, f),
        Block::Box(x) => blocks_from(&path.then(format_args!(".blocks")), &x.blocks, f),
        Block::Keep(x) => blocks_from(&path.then(format_args!(".blocks")), &x.blocks, f),
        Block::Columns(x) => blocks_from(&path.then(format_args!(".blocks")), &x.blocks, f),
        Block::Margin(m) => {
            inlines_from(&path.then(format_args!(".content")), &m.content, f);
            blocks_from(&path.then(format_args!(".blocks")), &m.blocks, f);
        }
        Block::List(l) => {
            for (i, item) in l.items.iter().enumerate() {
                if let ListItem::Blocks(bs) = item {
                    blocks_from(&path.then(format_args!(".items[{i}]")), bs, f);
                }
            }
        }
        Block::Table(t) => {
            for (kind, rows) in [("header", &t.header), ("rows", &t.rows)] {
                for (r, row) in rows.iter().enumerate() {
                    for (c, cell) in row.iter().enumerate() {
                        if let Cell::Full(spec) = cell {
                            inlines_from(&path.then(format_args!(".{kind}[{r}][{c}].content")), &spec.content, f);
                            blocks_from(&path.then(format_args!(".{kind}[{r}][{c}].blocks")), &spec.blocks, f);
                        }
                    }
                }
            }
        }
        Block::Canvas(c) => {
            for (i, e) in c.elements.iter().enumerate() {
                element_from(&path.then(format_args!(".elements[{i}]")), e, f);
            }
        }
        Block::Row(r) => {
            for (i, c) in r.cells.iter().enumerate() {
                blocks_from(&path.then(format_args!(".cells[{i}].blocks")), &c.blocks, f);
            }
        }
        Block::Grid(g) => {
            for (i, c) in g.cells.iter().enumerate() {
                blocks_from(&path.then(format_args!(".cells[{i}].blocks")), &c.blocks, f);
            }
        }
        _ => {}
    }
}

fn element_from<'a, P: Path>(path: &P, e: &'a Element, f: &mut dyn FnMut(&str, Node<'a>)) {
    f(path.text(), Node::Element(e));
    match e {
        Element::Text(t) => {
            inlines_from(&path.then(format_args!(".content")), &t.content, f);
            blocks_from(&path.then(format_args!(".blocks")), &t.blocks, f);
        }
        Element::Group(g) => {
            for (i, c) in g.children.iter().enumerate() {
                element_from(&path.then(format_args!(".children[{i}]")), c, f);
            }
        }
        Element::Panels(p) => {
            for (i, row) in p.rows.iter().enumerate() {
                for (j, panel) in row.panels.iter().enumerate() {
                    for (k, c) in panel.elements.iter().enumerate() {
                        element_from(&path.then(format_args!(".rows[{i}].panels[{j}].elements[{k}]")), c, f);
                    }
                }
            }
        }
        Element::Balloon(b) => inlines_from(&path.then(format_args!(".content")), &b.content, f),
        _ => {}
    }
}

fn inlines_from<'a, P: Path>(path: &P, list: &'a [Inline], f: &mut dyn FnMut(&str, Node<'a>)) {
    for (i, x) in list.iter().enumerate() {
        let p = path.then(format_args!("[{i}]"));
        f(p.text(), Node::Inline(x));
        if let Inline::Note(n) = x {
            inlines_from(&p.then(format_args!(".note")), &n.note, f);
        }
    }
}

/// Visits every [`crate::Style`] and [`crate::TextStyle`] anywhere in the
/// document (design, masters, content, inline overrides) without allocating
/// path strings or serializing to JSON.
pub fn visit_styles<'a>(
    doc: &'a Document,
    on_style: &mut dyn FnMut(&'a crate::Style),
    on_text: &mut dyn FnMut(&'a crate::TextStyle),
) {
    visit_design_styles(&doc.design, on_style, on_text);
    visit_content_styles(doc, on_style, on_text);
}

/// The part of [`visit_styles`] in the design: its base, its styles and
/// spans, and what its masters' elements set themselves.
pub fn visit_design_styles<'a>(
    design: &'a Design,
    on_style: &mut dyn FnMut(&'a crate::Style),
    on_text: &mut dyn FnMut(&'a crate::TextStyle),
) {
    on_style(&design.base);
    on_text(&design.base.text);
    for st in design.styles.values() {
        on_style(st);
        on_text(&st.text);
    }
    for sp in design.spans.values() {
        on_text(sp);
    }
    for m in design.masters.values() {
        styles_in_elements(&m.background, on_style, on_text);
        styles_in_elements(&m.foreground, on_style, on_text);
    }
}

/// The part of [`visit_styles`] in the content: what its blocks, elements
/// and runs set themselves.
pub fn visit_content_styles<'a>(
    doc: &'a Document,
    on_style: &mut dyn FnMut(&'a crate::Style),
    on_text: &mut dyn FnMut(&'a crate::TextStyle),
) {
    for item in &doc.content {
        visit_item_styles(item, on_style, on_text);
    }
}

/// The part of [`visit_content_styles`] in one item of the content.
pub fn visit_item_styles<'a>(
    item: &'a Item,
    on_style: &mut dyn FnMut(&'a crate::Style),
    on_text: &mut dyn FnMut(&'a crate::TextStyle),
) {
    match item {
        Item::Section(s) => styles_in_blocks(&s.flow, on_style, on_text),
        Item::Page(p) => styles_in_elements(&p.elements, on_style, on_text),
        Item::Spread(s) => {
            styles_in_elements(&s.left.elements, on_style, on_text);
            styles_in_elements(&s.right.elements, on_style, on_text);
        }
    }
}

fn styles_in_inlines<'a>(list: &'a [Inline], on_text: &mut dyn FnMut(&'a crate::TextStyle)) {
    for x in list {
        match x {
            Inline::Run(r) => on_text(&r.set),
            Inline::Field(fd) => on_text(&fd.set),
            Inline::Note(n) => styles_in_inlines(&n.note, on_text),
            _ => {}
        }
    }
}

fn styles_in_elements<'a>(
    list: &'a [Element],
    on_style: &mut dyn FnMut(&'a crate::Style),
    on_text: &mut dyn FnMut(&'a crate::TextStyle),
) {
    for e in list {
        match e {
            Element::Text(t) => {
                if let Some(s) = &t.set {
                    on_style(s);
                    on_text(&s.text);
                }
                if let Some(crate::element::Clip::Spec(crate::element::ClipSpec::Text(ct))) = &t.clip {
                    on_text(&ct.style);
                }
                styles_in_inlines(&t.content, on_text);
                styles_in_blocks(&t.blocks, on_style, on_text);
            }
            Element::Image(i) => {
                if let Some(crate::element::Clip::Spec(crate::element::ClipSpec::Text(ct))) = &i.clip {
                    on_text(&ct.style);
                }
            }
            Element::Rect(s) | Element::Ellipse(s) => {
                if let Some(crate::element::Clip::Spec(crate::element::ClipSpec::Text(ct))) = &s.clip {
                    on_text(&ct.style);
                }
            }
            Element::Lettering(l) => on_text(&l.style),
            Element::LetterGrid(g) => {
                if let Some(t) = &g.set {
                    on_text(t);
                }
            }
            Element::Balloon(b) => {
                if let Some(s) = &b.set {
                    on_style(s);
                    on_text(&s.text);
                }
                styles_in_inlines(&b.content, on_text);
            }
            Element::Group(g) => {
                if let Some(crate::element::Clip::Spec(crate::element::ClipSpec::Text(ct))) = &g.clip {
                    on_text(&ct.style);
                }
                styles_in_elements(&g.children, on_style, on_text);
            }
            Element::Panels(p) => {
                for row in &p.rows {
                    for panel in &row.panels {
                        styles_in_elements(&panel.elements, on_style, on_text);
                    }
                }
            }
            _ => {}
        }
    }
}

fn styles_in_blocks<'a>(
    list: &'a [Block],
    on_style: &mut dyn FnMut(&'a crate::Style),
    on_text: &mut dyn FnMut(&'a crate::TextStyle),
) {
    for b in list {
        match b {
            Block::P(p) => {
                if let Some(s) = &p.set {
                    on_style(s);
                    on_text(&s.text);
                }
                styles_in_inlines(&p.content, on_text);
            }
            Block::H(h) => {
                if let Some(s) = &h.set {
                    on_style(s);
                    on_text(&s.text);
                }
                styles_in_inlines(&h.content, on_text);
            }
            Block::Figure(fig) => styles_in_inlines(&fig.caption_content, on_text),
            Block::Box(x) => styles_in_blocks(&x.blocks, on_style, on_text),
            Block::Keep(x) => styles_in_blocks(&x.blocks, on_style, on_text),
            Block::Columns(x) => styles_in_blocks(&x.blocks, on_style, on_text),
            Block::Margin(m) => {
                styles_in_inlines(&m.content, on_text);
                styles_in_blocks(&m.blocks, on_style, on_text);
            }
            Block::List(l) => {
                for item in &l.items {
                    if let ListItem::Blocks(bs) = item {
                        styles_in_blocks(bs, on_style, on_text);
                    }
                }
            }
            Block::Table(t) => {
                for rows in [&t.header, &t.rows] {
                    for row in rows {
                        for cell in row {
                            if let Cell::Full(spec) = cell {
                                if let Some(s) = &spec.set {
                                    on_style(s);
                                    on_text(&s.text);
                                }
                                styles_in_inlines(&spec.content, on_text);
                                styles_in_blocks(&spec.blocks, on_style, on_text);
                            }
                        }
                    }
                }
            }
            Block::Canvas(c) => styles_in_elements(&c.elements, on_style, on_text),
            Block::Row(r) => {
                for c in &r.cells {
                    styles_in_blocks(&c.blocks, on_style, on_text);
                }
            }
            Block::Grid(g) => {
                for c in &g.cells {
                    styles_in_blocks(&c.blocks, on_style, on_text);
                }
            }
            _ => {}
        }
    }
}

fn value_has_key(v: &serde_json::Value, key: &str) -> bool {
    match v {
        serde_json::Value::Object(map) => map.contains_key(key) || map.values().any(|c| value_has_key(c, key)),
        serde_json::Value::Array(arr) => arr.iter().any(|c| value_has_key(c, key)),
        _ => false,
    }
}

fn value_has_str_field(v: &serde_json::Value, key: &str, expected: &str) -> bool {
    match v {
        serde_json::Value::Object(map) => {
            map.get(key).and_then(serde_json::Value::as_str) == Some(expected)
                || map.values().any(|c| value_has_str_field(c, key, expected))
        }
        serde_json::Value::Array(arr) => arr.iter().any(|c| value_has_str_field(c, key, expected)),
        _ => false,
    }
}

/// Whether any style, span, block, element or run sets letter spacing (`tracking`).
pub fn has_tracking(doc: &Document) -> bool {
    design_has_tracking(&doc.design) || doc.content.iter().any(item_has_tracking)
}

/// The part of [`has_tracking`] in the design.
pub fn design_has_tracking(design: &Design) -> bool {
    let mut found = false;
    visit_design_styles(design, &mut |_| {}, &mut |t| found |= t.tracking.is_some());
    found
        || design.components.values().any(|c| {
            c.elements.iter().chain(c.blocks.iter()).any(|v| value_has_key(v, "tracking"))
        })
}

/// The part of [`has_tracking`] in one item of the content.
pub fn item_has_tracking(item: &Item) -> bool {
    let mut found = false;
    visit_item_styles(item, &mut |_| {}, &mut |t| found |= t.tracking.is_some());
    found
}

/// Whether any figure in `doc.content` (or a component template) is a full-bleed plate (`plate: "bleed"`).
pub fn has_bleed_plates(doc: &Document) -> bool {
    doc.content.iter().any(item_has_bleed_plates) || design_has_bleed_plates(&doc.design)
}

/// The part of [`has_bleed_plates`] in the design: its component templates.
pub fn design_has_bleed_plates(design: &Design) -> bool {
    design.components.values().any(|c| {
        c.elements.iter().chain(c.blocks.iter()).any(|v| value_has_str_field(v, "plate", "bleed"))
    })
}

/// The part of [`has_bleed_plates`] in one item of the content.
pub fn item_has_bleed_plates(item: &Item) -> bool {
    fn in_blocks(list: &[Block]) -> bool {
        for b in list {
            match b {
                Block::Figure(f) if f.plate.as_deref() == Some("bleed") => return true,
                Block::Box(x) if in_blocks(&x.blocks) => return true,
                Block::Keep(x) if in_blocks(&x.blocks) => return true,
                Block::Columns(x) if in_blocks(&x.blocks) => return true,
                Block::Margin(m) if in_blocks(&m.blocks) => return true,
                Block::List(l) => {
                    if l.items.iter().any(|it| matches!(it, ListItem::Blocks(bs) if in_blocks(bs))) {
                        return true;
                    }
                }
                Block::Table(t) => {
                    if t.header.iter().chain(t.rows.iter()).any(|row| {
                        row.iter().any(|cell| matches!(cell, Cell::Full(spec) if in_blocks(&spec.blocks)))
                    }) {
                        return true;
                    }
                }
                Block::Canvas(c) if in_elements(&c.elements) => return true,
                Block::Row(r) if r.cells.iter().any(|c| in_blocks(&c.blocks)) => return true,
                Block::Grid(g) if g.cells.iter().any(|c| in_blocks(&c.blocks)) => return true,
                _ => {}
            }
        }
        false
    }

    fn in_elements(list: &[Element]) -> bool {
        for e in list {
            match e {
                Element::Text(t) if in_blocks(&t.blocks) => return true,
                Element::Group(g) if in_elements(&g.children) => return true,
                Element::Panels(p) => {
                    if p.rows.iter().any(|r| r.panels.iter().any(|pn| in_elements(&pn.elements))) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    match item {
        Item::Section(s) => in_blocks(&s.flow),
        Item::Page(p) => in_elements(&p.elements),
        Item::Spread(s) => in_elements(&s.left.elements) || in_elements(&s.right.elements),
    }
}
