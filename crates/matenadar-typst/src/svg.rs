//! A page as an SVG, byte for byte as Typst writes it. Typst traces, hashes and spells out each
//! letter of a page anew, though how one is written depends only on its font and size, on its
//! text's color and on where it stands. So here Typst writes each letter once, on a page of
//! its own, and the page itself with the same single letter for every text, which gives the
//! texts' places and colors. The letters the texts have are then put in.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Mutex};

use matenadar_model::units::push_decimal;
use ttf_parser::GlyphId;
use typst::foundations::{Content, Smart};
use typst::layout::{Abs, Em, Frame, FrameItem, Point, Size};
use typst::syntax::Span;
use typst::text::color::should_outline;
use typst::text::{FontInstance, Glyph, TextItem};
use typst::visualize::{Color, FixedStroke, Paint};
use typst_layout::Page;
use typst_svg::SvgOptions;

/// `typst_svg::svg`, in a fraction of the time where the page has text.
pub(crate) fn svg(page: &Page, opts: &SvgOptions) -> String {
    let svg = lettered(page, opts).unwrap_or_else(|| typst_svg::svg(page, opts));
    debug_assert!(svg == typst_svg::svg(page, opts), "a page as Typst writes it");
    svg
}

/// The page, if it has text and nothing that only Typst can write.
fn lettered(page: &Page, opts: &SvgOptions) -> Option<String> {
    if opts.pretty || matches!(&page.fill, Smart::Custom(Some(fill)) if tiled(fill)) {
        return None;
    }
    let mut letters = Letters::default();
    let frame = letters.take(&page.frame, &mut *KNOWN.lock().ok()?)?;
    letters.first?;
    letters.learn()?;
    let svg = typst_svg::svg(&Page { frame, ..page.clone() }, opts);
    letters.put(&svg)
}

/// A letter as Typst writes it.
struct Letter {
    /// Its tag, up to the numbers of where it stands.
    tag: String,
    /// Its shape, which goes with the page's definitions.
    shape: String,
}

/// The letters written of late, by font and size: `None` for a glyph that doesn't show.
#[derive(Default)]
struct Known {
    faces: Vec<KnownFace>,
    bytes: usize,
}

struct KnownFace {
    font: FontInstance,
    size: Abs,
    glyphs: HashMap<u16, Option<Arc<Letter>>>,
}

static KNOWN: Mutex<Known> = Mutex::new(Known { faces: Vec::new(), bytes: 0 });

/// What the letters kept may come to: more than a book of a few thousand characters has.
const KNOWN_BYTES: usize = if cfg!(target_arch = "wasm32") { 4 << 20 } else { 16 << 20 };

/// Forgets the letters kept.
pub(crate) fn clear_caches() {
    if let Ok(mut known) = KNOWN.lock() {
        *known = Known::default();
    }
}

impl Known {
    fn face(&mut self, font: &FontInstance, size: Abs) -> &mut KnownFace {
        let at = self.faces.iter().position(|face| face.size == size && face.font == *font).unwrap_or_else(|| {
            self.bytes += 256;
            self.faces.push(KnownFace { font: font.clone(), size, glyphs: HashMap::new() });
            self.faces.len() - 1
        });
        &mut self.faces[at]
    }

    fn keep(&mut self, font: &FontInstance, size: Abs, glyph: u16, letter: Arc<Letter>) {
        if self.bytes > KNOWN_BYTES {
            *self = Known::default();
        }
        self.bytes += letter.tag.len() + letter.shape.len();
        self.face(font, size).glyphs.insert(glyph, Some(letter));
    }
}

/// The letters of a page.
#[derive(Default)]
struct Letters<'a> {
    faces: Vec<Face<'a>>,
    /// Each letter once, in the order the page first has them.
    all: Vec<(&'a TextItem, u16, Option<Arc<Letter>>)>,
    /// The one that stands for all in what Typst writes of the page.
    first: Option<(&'a TextItem, u16)>,
    /// The texts that show, in the order they are drawn.
    texts: Vec<Text<'a>>,
    /// Where the glyphs of `texts` are in `all`, or `BLANK`.
    places: Vec<usize>,
}

/// A font at a size.
struct Face<'a> {
    /// A text in it.
    text: &'a TextItem,
    /// Where its glyphs are in `Letters::all`, or `BLANK`, or `NEW`.
    places: Vec<usize>,
}

struct Text<'a> {
    text: &'a TextItem,
    /// Its glyphs in `Letters::places`.
    glyphs: Range<usize>,
    /// Whether Typst writes it all: its color isn't the same all over.
    whole: bool,
}

/// The place of a glyph that doesn't show.
const BLANK: usize = usize::MAX;
/// The place of a glyph that hasn't been looked up.
const NEW: usize = usize::MAX - 1;

impl<'a> Letters<'a> {
    /// Takes the letters from a frame and leaves the first in each text's place; `None` if
    /// there is something in it that only Typst can write.
    fn take(&mut self, frame: &'a Frame, known: &mut Known) -> Option<Frame> {
        let mut left = Frame::new(frame.size(), frame.kind());
        for (pos, item) in frame.items() {
            let item = match item {
                FrameItem::Text(text) => FrameItem::Text(self.take_text(text, known)?),
                FrameItem::Group(group) => {
                    let mut left = group.clone();
                    left.frame = self.take(&group.frame, known)?;
                    FrameItem::Group(left)
                }
                // A tiling may have letters of its own.
                FrameItem::Shape(shape, _) if shape.fill.as_ref().is_some_and(tiled) || stroke_tiled(&shape.stroke) => return None,
                item => item.clone(),
            };
            left.push(*pos, item);
        }
        Some(left)
    }

    fn take_text(&mut self, text: &'a TextItem, known: &mut Known) -> Option<TextItem> {
        if tiled(&text.fill) || stroke_tiled(&text.stroke) {
            return None;
        }
        let face = self.faces.iter().position(|face| face.text.size == text.size && face.text.font == text.font);
        let face = face.unwrap_or_else(|| {
            self.faces.push(Face { text, places: Vec::new() });
            self.faces.len() - 1
        });
        let places = &mut self.faces[face].places;
        let from = self.places.len();
        for glyph in &text.glyphs {
            let id = glyph.id as usize;
            if places.len() <= id {
                places.resize(id + 1, NEW);
            }
            if places[id] == NEW {
                let glyphs = &mut known.face(&text.font, text.size).glyphs;
                let letter = match glyphs.get(&glyph.id) {
                    Some(letter) => letter.clone().map(Some),
                    None if !should_outline(&text.font, GlyphId(glyph.id)) => return None,
                    None if text.font.ttf().glyph_bounding_box(GlyphId(glyph.id)).is_some() => Some(None),
                    None => {
                        glyphs.insert(glyph.id, None);
                        None
                    }
                };
                places[id] = BLANK;
                if let Some(letter) = letter {
                    places[id] = self.all.len();
                    self.all.push((text, glyph.id, letter));
                }
            }
            self.places.push(places[id]);
        }
        let glyphs = from..self.places.len();
        let Some(&place) = self.places[glyphs.clone()].iter().find(|&&place| place != BLANK) else {
            return Some(TextItem { glyphs: Vec::new(), ..text.clone() });
        };
        let solid = |paint: &Paint| matches!(paint, Paint::Solid(_));
        let whole = !solid(&text.fill) || text.stroke.as_ref().is_some_and(|stroke| !solid(&stroke.paint));
        self.texts.push(Text { text, glyphs, whole });
        if whole {
            return Some(text.clone());
        }
        let (of, first) = *self.first.get_or_insert((self.all[place].0, self.all[place].1));
        Some(alike(of, [first], text.fill.clone(), text.stroke.clone()))
    }

    /// Has Typst write the letters that aren't known, on a page of their own.
    fn learn(&mut self) -> Option<()> {
        let new: Vec<usize> = (0..self.all.len()).filter(|&at| self.all[at].2.is_none()).collect();
        if new.is_empty() {
            return Some(());
        }
        let mut frame = Frame::soft(Size::zero());
        for &at in &new {
            let (of, glyph, _) = &self.all[at];
            frame.push(Point::zero(), FrameItem::Text(alike(of, [*glyph], Color::BLACK.into(), None)));
        }
        let page = Page {
            frame,
            bleed: Default::default(),
            fill: Smart::Custom(None),
            numbering: None,
            supplement: Content::empty(),
            number: 1,
        };
        let svg = typst_svg::svg(&page, &SvgOptions::default());
        let mut tags = Tags { svg: &svg, at: 0 };
        let letters: Vec<_> = tags.by_ref().filter_map(|tag| letter(&svg[tag])).take(new.len()).collect();
        tags.find(|tag| &svg[tag.clone()] == "<defs>")?;
        let mut known = KNOWN.lock().ok()?;
        for (&at, (tag, _)) in new.iter().zip(letters) {
            let shape = &svg[tags.next()?.start..tags.nth(1)?.end];
            let name = tag.strip_prefix(r##"<use xlink:href="#"##)?.strip_suffix(r#" x=""#)?;
            if !shape.strip_prefix(r#"<symbol id=""#)?.starts_with(name) || !shape.ends_with("</symbol>") {
                return None;
            }
            let (of, glyph, letter) = &mut self.all[at];
            let new = Arc::new(Letter { tag: tag.to_owned(), shape: shape.to_owned() });
            known.keep(&of.font, of.size, *glyph, new.clone());
            *letter = Some(new);
        }
        Some(())
    }

    /// Puts the letters into the SVG of a page as `take` left it.
    fn put(&self, svg: &str) -> Option<String> {
        let letters: Vec<&Letter> = self.all.iter().map(|(.., letter)| letter.as_deref()).collect::<Option<_>>()?;
        let shapes: usize = letters.iter().map(|letter| letter.shape.len()).sum();
        let mut out = String::with_capacity(svg.len() + shapes + 128 * self.places.len());
        let mut tags = Tags { svg, at: 0 };
        let mut done = 0;
        for Text { text, glyphs, whole } in &self.texts {
            let mut next = || tags.find_map(|tag| letter(&svg[tag.clone()]).map(|(_, end)| (tag, end)));
            let places = &self.places[glyphs.clone()];
            if *whole {
                for _ in places.iter().filter(|&&place| place != BLANK) {
                    next()?;
                }
                continue;
            }
            let (tag, end) = next()?;
            out.push_str(&svg[done..tag.start]);
            done = tag.end;
            let (mut x, mut y) = (Abs::zero(), Abs::zero());
            for (glyph, &place) in text.glyphs.iter().zip(places) {
                if let Some(letter) = letters.get(place) {
                    out.push_str(&letter.tag);
                    push_points(&mut out, x + glyph.x_offset.at(text.size))?;
                    out.push_str(r#"" y=""#);
                    push_points(&mut out, y + glyph.y_offset.at(text.size))?;
                    out.push_str(end);
                }
                x += glyph.x_advance.at(text.size);
                y += glyph.y_advance.at(text.size);
            }
        }
        // The first definitions are the letters' shapes.
        let shapes = tags.find(|tag| &svg[tag.clone()] == "<defs>")?.end;
        out.push_str(&svg[done..shapes]);
        letters.iter().for_each(|letter| out.push_str(&letter.shape));
        out.push_str(&svg[tags.find(|tag| &svg[tag.clone()] == "</defs>")?.start..]);
        Some(out)
    }
}

fn tiled(paint: &Paint) -> bool {
    matches!(paint, Paint::Tiling(_))
}

fn stroke_tiled(stroke: &Option<FixedStroke>) -> bool {
    stroke.as_ref().is_some_and(|stroke| tiled(&stroke.paint))
}

/// A text in the font and size of `text`, of glyphs that all stand where it starts, as `letter`
/// expects them.
fn alike<const N: usize>(text: &TextItem, glyphs: [u16; N], fill: Paint, stroke: Option<FixedStroke>) -> TextItem {
    let none = Em::zero();
    TextItem {
        font: text.font.clone(),
        size: text.size,
        fill,
        stroke,
        lang: text.lang,
        region: text.region,
        text: Default::default(),
        glyphs: glyphs
            .map(|id| Glyph { id, x_advance: none, x_offset: none, y_advance: none, y_offset: none, range: 0..0, span: (Span::detached(), 0) })
            .into(),
    }
}

/// What there is of a letter's tag before and after the numbers of where it stands, if those
/// are zero.
fn letter(tag: &str) -> Option<(&str, &str)> {
    const PLACE: &str = r#" x="0" y="0""#;
    if !tag.starts_with("<use ") {
        return None;
    }
    // One of a text that Typst writes for good may stand anywhere.
    Some(tag.split_once(PLACE).map_or((tag, ""), |(start, end)| (&tag[..start.len() + 4], &tag[tag.len() - end.len() - 1..])))
}

/// Writes a number of points as Typst does, to a billionth; `None` where it might have an
/// exponent.
fn push_points(out: &mut String, points: Abs) -> Option<()> {
    let steps = (1e9 * points.to_pt()).round();
    if steps != 0.0 && !(1e4..1e15).contains(&steps.abs()) {
        return None;
    }
    push_decimal(out, steps as i64, 9);
    Some(())
}

/// The tags of an SVG, one after the other.
struct Tags<'a> {
    svg: &'a str,
    at: usize,
}

impl Iterator for Tags<'_> {
    type Item = Range<usize>;

    fn next(&mut self) -> Option<Range<usize>> {
        let start = self.at + self.svg[self.at..].find('<')?;
        let mut end = start;
        // A quoted value may have anything in it but a quote.
        loop {
            end += self.svg.as_bytes()[end..].iter().position(|b| matches!(b, b'"' | b'>'))? + 1;
            if self.svg.as_bytes()[end - 1] == b'>' {
                self.at = end;
                return Some(start..end);
            }
            end += self.svg[end..].find('"')? + 1;
        }
    }
}

#[cfg(all(test, feature = "embedded-fonts"))]
mod tests {
    use super::*;
    use crate::world::{Files, Fonts, MtWorld, Virtual};

    /// Pages with text of every kind, and whether it can be put in here.
    const PAGES: [(bool, &str); 14] = [
        // Fonts, sizes, ligatures, accents, marks, spaces and letters there are no glyphs of.
        (true, r#"Affluent office staff, Žižek   piñata. #text(size: 7.3pt)[Affluent] #text(font: "DejaVu Sans Mono")[let x = 0;] שָׁלוֹם #super[2] 🦀 ~ .."#),
        (true, r#"$ sum_(k=0)^n k^2 = integral_0^infinity (sqrt(x + 1/2)) / x^3 dif x $"#),
        (true, r#"#text(fill: rgb("12345678"))[See] #text(fill: cmyk(10%, 20%, 30%, 40%))[through] #text(fill: oklch(60%, 0.2, 40deg))[it], #text(tracking: 3.1pt, spacing: 200%)[far and wide]"#),
        // A tag in what isn't one, quotes and a text of blanks alone.
        (true, r#"#link("https://a.b/?q=<use x=\"0\" y=\"0\"/><defs>&'>")[a link] #link("https://a.b/<g>\"</defs>")[another] #box(stroke: 1pt, text(size: 30pt, "   ")) end"#),
        (true, r#"#rotate(33deg)[Turned #scale(x: -140%, y: 70%)[and mirrored]] #box(clip: true, width: 30pt, radius: 4pt)[cut off here] #place(dx: 90pt, dy: -20pt, rotate(-90deg, reflow: true)[up])"#),
        // Outlines, and paints that Typst writes itself.
        (true, r#"#text(stroke: 0.4pt + red)[outlined] #text(stroke: (paint: blue, dash: "dashed", cap: "round"), fill: white)[dashed] plain"#),
        (true, r#"Before #text(fill: gradient.linear(red, blue))[a gradient all over] between #text(stroke: 1pt + gradient.radial(green, black))[around] after"#),
        (true, r#"#set page(fill: gradient.conic(red, white)); #rect(fill: gradient.linear(aqua, black), stroke: 2pt + gradient.linear(black, aqua))[in a box]"#),
        // What only Typst writes.
        (false, r#"#rect(width: 40pt, height: 20pt, fill: red)"#),
        (false, r#"#text(fill: gradient.linear(red, blue))[nothing but a gradient]"#),
        (false, r#"Text and #text(fill: tiling(size: (9pt, 9pt), text(size: 8pt)[a]))[more of it]"#),
        (false, r#"Text and #rect(stroke: 4pt + tiling(size: (9pt, 9pt), text(size: 8pt)[a]))[more of it]"#),
        (false, r#"#set page(fill: tiling(size: (20pt, 20pt), [a])); Text on text"#),
        (false, r#"Text and #text(size: 0.00001pt)[all but none]"#),
    ];

    /// The frame with its letters going up and down, as no font that comes with Typst has them.
    fn dancing(frame: &Frame) -> Frame {
        let mut out = Frame::new(frame.size(), frame.kind());
        for (pos, item) in frame.items() {
            let mut item = item.clone();
            match &mut item {
                FrameItem::Group(group) => group.frame = dancing(&group.frame),
                FrameItem::Text(text) => {
                    for (n, glyph) in text.glyphs.iter_mut().enumerate() {
                        glyph.y_offset = Em::new((n % 5) as f64 / 7.0 - 0.3);
                        glyph.y_advance = Em::new(0.05);
                    }
                }
                _ => {}
            }
            out.push(*pos, item);
        }
        out
    }

    #[test]
    fn a_page_is_written_as_typst_writes_it() {
        let source: String = ["#set page(width: 220pt, height: 160pt, margin: 20pt, bleed: 9pt)\n".into()]
            .into_iter()
            .chain(PAGES.iter().map(|(_, page)| format!("#[{page}]\n#pagebreak(weak: true)\n")))
            .collect();
        let world = MtWorld::new(source, Files::memory(), Fonts::new(&[], false).into(), Virtual::default());
        let document = crate::compile::compile(&world).unwrap_or_else(|errors| panic!("{errors:?}")).document;
        assert_eq!(document.pages().len(), PAGES.len());
        let dancing = document.pages().iter().map(|page| Page { frame: dancing(&page.frame), ..page.clone() });
        let pages: Vec<Page> = document.pages().iter().cloned().chain(dancing).collect();
        for full in [0, KNOWN_BYTES - 6000, KNOWN_BYTES + 1] {
            clear_caches();
            for (page, (here, text)) in pages.iter().zip(PAGES.iter().cycle().copied()) {
                for render_bleed in [true, false] {
                    let opts = SvgOptions { render_bleed, ..Default::default() };
                    let theirs = typst_svg::svg(page, &opts);
                    // Written anew, from what was kept, and as the store is emptied.
                    KNOWN.lock().unwrap().bytes += full;
                    for _ in 0..2 {
                        let ours = lettered(page, &opts);
                        assert_eq!(ours.is_some(), here, "{text}");
                        assert!(ours.is_none_or(|ours| ours == theirs), "{text}");
                        assert!(svg(page, &opts) == theirs, "{text}");
                    }
                }
                let opts = SvgOptions { pretty: true, ..Default::default() };
                assert!(svg(page, &opts) == typst_svg::svg(page, &opts), "{text}");
            }
        }
    }
}
