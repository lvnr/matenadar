//! Visiting every block, element and inline of a document, with its path.

use crate::block::{Block, Cell, Inline, ListItem};
use crate::element::Element;
use crate::{Document, Item};

pub enum Node<'a> {
    Item(&'a Item),
    Block(&'a Block),
    Element(&'a Element),
    Inline(&'a Inline),
}

/// Calls `f` for every node, with a path such as `content[2].flow[5]`.
pub fn walk<'a>(doc: &'a Document, f: &mut dyn FnMut(&str, Node<'a>)) {
    for (i, m) in doc.design.masters.iter() {
        for (j, e) in m.background.iter().enumerate() {
            element(&format!("design.masters.{i}.background[{j}]"), e, f);
        }
        for (j, e) in m.foreground.iter().enumerate() {
            element(&format!("design.masters.{i}.foreground[{j}]"), e, f);
        }
    }
    for (i, item) in doc.content.iter().enumerate() {
        let path = format!("content[{i}]");
        f(&path, Node::Item(item));
        match item {
            Item::Section(s) => blocks(&format!("{path}.flow"), &s.flow, f),
            Item::Page(p) => {
                for (j, e) in p.elements.iter().enumerate() {
                    element(&format!("{path}.elements[{j}]"), e, f);
                }
            }
            Item::Spread(s) => {
                for (side, sp) in [("left", &s.left), ("right", &s.right)] {
                    for (j, e) in sp.elements.iter().enumerate() {
                        element(&format!("{path}.{side}.elements[{j}]"), e, f);
                    }
                }
            }
        }
    }
}

pub fn blocks<'a>(path: &str, list: &'a [Block], f: &mut dyn FnMut(&str, Node<'a>)) {
    for (i, b) in list.iter().enumerate() {
        block(&format!("{path}[{i}]"), b, f);
    }
}

pub fn block<'a>(path: &str, b: &'a Block, f: &mut dyn FnMut(&str, Node<'a>)) {
    f(path, Node::Block(b));
    match b {
        Block::P(p) => inlines(&format!("{path}.content"), &p.content, f),
        Block::H(h) => inlines(&format!("{path}.content"), &h.content, f),
        Block::Figure(fig) => inlines(&format!("{path}.caption_content"), &fig.caption_content, f),
        Block::Box(x) => blocks(&format!("{path}.blocks"), &x.blocks, f),
        Block::Keep(x) => blocks(&format!("{path}.blocks"), &x.blocks, f),
        Block::Columns(x) => blocks(&format!("{path}.blocks"), &x.blocks, f),
        Block::Margin(m) => {
            inlines(&format!("{path}.content"), &m.content, f);
            blocks(&format!("{path}.blocks"), &m.blocks, f);
        }
        Block::List(l) => {
            for (i, item) in l.items.iter().enumerate() {
                if let ListItem::Blocks(bs) = item {
                    blocks(&format!("{path}.items[{i}]"), bs, f);
                }
            }
        }
        Block::Table(t) => {
            for (kind, rows) in [("header", &t.header), ("rows", &t.rows)] {
                for (r, row) in rows.iter().enumerate() {
                    for (c, cell) in row.iter().enumerate() {
                        if let Cell::Full(spec) = cell {
                            inlines(&format!("{path}.{kind}[{r}][{c}].content"), &spec.content, f);
                            blocks(&format!("{path}.{kind}[{r}][{c}].blocks"), &spec.blocks, f);
                        }
                    }
                }
            }
        }
        Block::Canvas(c) => {
            for (i, e) in c.elements.iter().enumerate() {
                element(&format!("{path}.elements[{i}]"), e, f);
            }
        }
        Block::Row(r) => {
            for (i, c) in r.cells.iter().enumerate() {
                blocks(&format!("{path}.cells[{i}].blocks"), &c.blocks, f);
            }
        }
        Block::Grid(g) => {
            for (i, c) in g.cells.iter().enumerate() {
                blocks(&format!("{path}.cells[{i}].blocks"), &c.blocks, f);
            }
        }
        _ => {}
    }
}

pub fn element<'a>(path: &str, e: &'a Element, f: &mut dyn FnMut(&str, Node<'a>)) {
    f(path, Node::Element(e));
    match e {
        Element::Text(t) => {
            inlines(&format!("{path}.content"), &t.content, f);
            blocks(&format!("{path}.blocks"), &t.blocks, f);
        }
        Element::Group(g) => {
            for (i, c) in g.children.iter().enumerate() {
                element(&format!("{path}.children[{i}]"), c, f);
            }
        }
        Element::Panels(p) => {
            for (i, row) in p.rows.iter().enumerate() {
                for (j, panel) in row.panels.iter().enumerate() {
                    for (k, c) in panel.elements.iter().enumerate() {
                        element(&format!("{path}.rows[{i}].panels[{j}].elements[{k}]"), c, f);
                    }
                }
            }
        }
        Element::Balloon(b) => inlines(&format!("{path}.content"), &b.content, f),
        _ => {}
    }
}

pub fn inlines<'a>(path: &str, list: &'a [Inline], f: &mut dyn FnMut(&str, Node<'a>)) {
    for (i, x) in list.iter().enumerate() {
        let p = format!("{path}[{i}]");
        f(&p, Node::Inline(x));
        if let Inline::Note(n) = x {
            inlines(&format!("{p}.note"), &n.note, f);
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
    fn visit_inlines<'a>(list: &'a [Inline], on_text: &mut dyn FnMut(&'a crate::TextStyle)) {
        for x in list {
            match x {
                Inline::Run(r) => on_text(&r.set),
                Inline::Field(fd) => on_text(&fd.set),
                Inline::Note(n) => visit_inlines(&n.note, on_text),
                _ => {}
            }
        }
    }

    fn visit_elements<'a>(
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
                    visit_inlines(&t.content, on_text);
                    visit_blocks(&t.blocks, on_style, on_text);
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
                    visit_inlines(&b.content, on_text);
                }
                Element::Group(g) => {
                    if let Some(crate::element::Clip::Spec(crate::element::ClipSpec::Text(ct))) = &g.clip {
                        on_text(&ct.style);
                    }
                    visit_elements(&g.children, on_style, on_text);
                }
                Element::Panels(p) => {
                    for row in &p.rows {
                        for panel in &row.panels {
                            visit_elements(&panel.elements, on_style, on_text);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn visit_blocks<'a>(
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
                    visit_inlines(&p.content, on_text);
                }
                Block::H(h) => {
                    if let Some(s) = &h.set {
                        on_style(s);
                        on_text(&s.text);
                    }
                    visit_inlines(&h.content, on_text);
                }
                Block::Figure(fig) => visit_inlines(&fig.caption_content, on_text),
                Block::Box(x) => visit_blocks(&x.blocks, on_style, on_text),
                Block::Keep(x) => visit_blocks(&x.blocks, on_style, on_text),
                Block::Columns(x) => visit_blocks(&x.blocks, on_style, on_text),
                Block::Margin(m) => {
                    visit_inlines(&m.content, on_text);
                    visit_blocks(&m.blocks, on_style, on_text);
                }
                Block::List(l) => {
                    for item in &l.items {
                        if let ListItem::Blocks(bs) = item {
                            visit_blocks(bs, on_style, on_text);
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
                                    visit_inlines(&spec.content, on_text);
                                    visit_blocks(&spec.blocks, on_style, on_text);
                                }
                            }
                        }
                    }
                }
                Block::Canvas(c) => visit_elements(&c.elements, on_style, on_text),
                Block::Row(r) => {
                    for c in &r.cells {
                        visit_blocks(&c.blocks, on_style, on_text);
                    }
                }
                Block::Grid(g) => {
                    for c in &g.cells {
                        visit_blocks(&c.blocks, on_style, on_text);
                    }
                }
                _ => {}
            }
        }
    }

    on_style(&doc.design.base);
    on_text(&doc.design.base.text);
    for st in doc.design.styles.values() {
        on_style(st);
        on_text(&st.text);
    }
    for sp in doc.design.spans.values() {
        on_text(sp);
    }
    for m in doc.design.masters.values() {
        visit_elements(&m.background, on_style, on_text);
        visit_elements(&m.foreground, on_style, on_text);
    }
    for item in &doc.content {
        match item {
            Item::Section(s) => visit_blocks(&s.flow, on_style, on_text),
            Item::Page(p) => visit_elements(&p.elements, on_style, on_text),
            Item::Spread(s) => {
                visit_elements(&s.left.elements, on_style, on_text);
                visit_elements(&s.right.elements, on_style, on_text);
            }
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
    let mut found = false;
    visit_styles(
        doc,
        &mut |_| {},
        &mut |t| {
            if t.tracking.is_some() {
                found = true;
            }
        },
    );
    found
        || doc.design.components.values().any(|c| {
            c.elements.iter().chain(c.blocks.iter()).any(|v| value_has_key(v, "tracking"))
        })
}

/// Whether any figure in `doc.content` (or a component template) is a full-bleed plate (`plate: "bleed"`).
pub fn has_bleed_plates(doc: &Document) -> bool {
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

    doc.content.iter().any(|item| match item {
        Item::Section(s) => in_blocks(&s.flow),
        Item::Page(p) => in_elements(&p.elements),
        Item::Spread(s) => in_elements(&s.left.elements) || in_elements(&s.right.elements),
    }) || doc.design.components.values().any(|c| {
        c.elements.iter().chain(c.blocks.iter()).any(|v| value_has_str_field(v, "plate", "bleed"))
    })
}
