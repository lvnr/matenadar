//! Lays out again only what an edit changes. Typing changes the words of one
//! block, or of one element on a page, and mostly leaves everything around it
//! where it is. Then the rest of the layout stands, and what is new goes in
//! the old one's place.
//!
//! That this gives what laying everything out would is checked each time,
//! never assumed:
//!
//! - The change is within pieces of one section or page: single expressions
//!   of its content. Everything else there is the very same.
//! - Laid out alone, each piece as it was comes out as it is on the pages. It
//!   is there, once and the same, in every round of the layout too (see
//!   [`crate::compile`]).
//! - The piece as it is now asks nothing about the document, and tells it
//!   what the one before it told. Typst warns of the same things.
//! - What is around it can't move, for one of two reasons: it is a block that
//!   takes the same room ([`flow`], [`loose`]), or an element that takes none
//!   ([`placed`]).
//!
//! A layout of the whole program would then go through the same rounds, with
//! these pieces changed in each. Whatever doesn't pass is laid out whole.

mod desk;
mod flow;
mod frames;
mod loose;
mod placed;

use std::collections::HashMap;
use std::sync::OnceLock;

use typst::ecow::EcoVec;
use typst::foundations::{Content, Resolve, Scope, SequenceElem, Smart, StyleChain, StyledElem, Styles, Target, TargetElem};
use typst::introspection::{CounterUpdateElem, Location, MetadataElem};
use typst::layout::{Abs, ColumnsElem, Frame, LayoutElem, Length, PageElem, Paper, Rel, Size};
use typst::model::ParbreakElem;
use typst::syntax::ast::{self, AstNode as _};
use typst::syntax::{FileId, Span, SyntaxKind, SyntaxNode};
use typst::text::SpaceElem;
use typst::utils::{Numeric as _, hash128};
use typst_layout::Page;

use crate::compile::Compiled;
use crate::world::{MtWorld, SourceSnapshot, library};
use desk::{Desk, Effects, Warned, names};
use flow::Block;
use frames::names_outward;
use loose::Loose;
use placed::Placed;

/// How many edits may be put in place before everything is laid out again.
/// What Typst remembers of each stays until then.
const LIMIT: usize = 32;

/// How many pieces an edit may change before it is as well to lay out
/// everything.
const PIECES: usize = 8;

/// What pieces are laid out alone by, from one layout of the whole program to
/// the next.
pub(crate) struct Patcher {
    content: Content,
    rounds: Vec<EcoVec<Page>>,
    /// What a section's file knows by name: all of the prelude and the design.
    names: OnceLock<Option<Scope>>,
    /// The pieces laid out alone so far, by the span of the expression that
    /// makes each.
    spots: HashMap<Span, Spot>,
    patches: usize,
}

impl Patcher {
    pub fn new(compiled: &mut Compiled) -> Self {
        Self {
            content: std::mem::take(&mut compiled.content),
            rounds: std::mem::take(&mut compiled.rounds),
            names: OnceLock::new(),
            spots: HashMap::new(),
            patches: 0,
        }
    }

    /// How many edits were put in place since everything was laid out.
    pub fn patches(&self) -> usize {
        self.patches
    }

    /// The pages that a change to `file` changes, and their numbers (from 0),
    /// if laying out what it is in is enough. `was` has the source files from
    /// before it, `pages` are those laid out from them, and `had` and
    /// `effects` are the effects of the program before and after.
    pub fn patch(&mut self, world: &MtWorld, was: &SourceSnapshot, file: FileId, pages: &[Page], had: &Effects, effects: &Effects) -> Option<Vec<(usize, Page)>> {
        if self.patches >= LIMIT {
            return None;
        }
        let change = Change::between(was.source(file)?.root(), world.source_by_id(file)?.root())?;
        let pieces = change.pieces()?;
        // A marker that comes or goes is seen before any work is done.
        if !pieces.iter().all(|(old, new)| same_markers(old, new)) {
            return None;
        }
        let names = self.names.get_or_init(|| names(world, file)).as_ref()?;
        let desk = Desk { world, file, names, pages, rounds: &self.rounds, had, effects };
        let mut proofs = Proofs { pages, changed: Vec::new() };
        let mut spots = Vec::new();
        for (old, new) in pieces {
            let (content, warned) = desk.evaluate(new)?;
            if invisible(&content) {
                if old.full_text() != new.full_text() {
                    return None;
                }
                continue;
            }
            let piece = match self.spots.get(&old.span()) {
                Some(spot) if spot.warned != warned => return None,
                Some(spot) => spot.piece.renew(&desk, content, &mut proofs)?,
                None => {
                    let (before, was_warned) = desk.evaluate(old)?;
                    if was_warned != warned {
                        return None;
                    }
                    let setting = Setting::of(&self.content, change.within, change.place(old)?, &before, old.span())?;
                    Piece::replace(&desk, setting, before, content, &mut proofs)?
                }
            };
            spots.push((new.span(), Spot { piece, warned }));
        }
        for old in change.old {
            self.spots.remove(&old.span());
        }
        self.spots.extend(spots);
        self.patches += 1;
        Some(proofs.changed)
    }
}

/// A piece that was laid out alone.
struct Spot {
    piece: Piece,
    /// What Typst warned of when it made the content.
    warned: Warned,
}

/// A piece and where it is on the pages.
enum Piece {
    Block(Block),
    Loose(Loose),
    Placed(Placed),
}

impl Piece {
    /// Puts a piece in the place of one with other content, if laying that out
    /// alone gives what is there.
    fn replace(desk: &Desk, setting: Setting, old: Content, new: Content, proofs: &mut Proofs) -> Option<Self> {
        if flow::outside(&old).is_some() {
            Block::find(desk, setting, old)?.renew(desk, new, proofs).map(Self::Block)
        } else if old.is::<LayoutElem>() {
            Loose::find(desk, setting, &old)?.renew(desk, &new, proofs).map(Self::Loose)
        } else {
            Placed::replace(desk, setting, &old, &new, proofs).map(Self::Placed)
        }
    }

    /// Puts the piece as it is now in the place of the one before.
    fn renew(&self, desk: &Desk, content: Content, proofs: &mut Proofs) -> Option<Self> {
        match self {
            Self::Block(block) => block.renew(desk, content, proofs).map(Self::Block),
            Self::Loose(loose) => loose.renew(desk, &content, proofs).map(Self::Loose),
            Self::Placed(placed) => placed.renew(desk, &content, proofs).map(Self::Placed),
        }
    }
}

/// The pages in hand, with changes to some.
struct Proofs<'a> {
    pages: &'a [Page],
    changed: Vec<(usize, Page)>,
}

impl Proofs<'_> {
    /// A page as it is now.
    fn page(&self, index: usize) -> &Frame {
        let changed = self.changed.iter().find(|(i, _)| *i == index).map(|(_, page)| page);
        &changed.unwrap_or(&self.pages[index]).frame
    }

    /// A page to change.
    fn change(&mut self, index: usize) -> &mut Frame {
        let at = self.changed.iter().position(|(i, _)| *i == index).unwrap_or_else(|| {
            self.changed.push((index, self.pages[index].clone()));
            self.changed.len() - 1
        });
        &mut self.changed[at].1.frame
    }
}

/// What differs between two versions of a file with a section or a page.
struct Change<'a> {
    /// The content block of its `#page(…)[…]`.
    within: Span,
    /// The markup in that as it was.
    markup: &'a SyntaxNode,
    /// What of it is no more, and what stands there now.
    old: &'a [SyntaxNode],
    new: &'a [SyntaxNode],
}

impl<'a> Change<'a> {
    fn between(mut old: &'a SyntaxNode, mut new: &'a SyntaxNode) -> Option<Self> {
        use SyntaxKind::{Args, ContentBlock, FuncCall, Markup};
        let mut within = Span::detached();
        for kind in [FuncCall, Args, ContentBlock, Markup] {
            let ([a], [b]) = differing(old, new) else { return None };
            if a.kind() != kind || b.kind() != kind || a.span() != b.span() {
                return None;
            }
            if kind == ContentBlock {
                within = a.span();
            }
            (old, new) = (a, b);
        }
        let markup = old;
        let (old, new) = differing(old, new);
        Some(Self { within, markup, old, new })
    }

    /// The pieces that changed, before and after. What else differs has to
    /// say what it said.
    fn pieces(&self) -> Option<Vec<(&'a SyntaxNode, &'a SyntaxNode)>> {
        use SyntaxKind::{Hash, Label, Parbreak, Semicolon, Space};
        if self.old.len() != self.new.len() {
            return None;
        }
        let mut pieces = Vec::new();
        for (old, new) in self.old.iter().zip(self.new) {
            if old.kind() != new.kind() {
                return None;
            }
            if matches!(old.kind(), Hash | Label | Parbreak | Semicolon | Space) {
                if old.leaf_text() != new.leaf_text() {
                    return None;
                }
                continue;
            }
            if old.diagnosis().either() || new.diagnosis().either() || pieces.len() == PIECES {
                return None;
            }
            pieces.push((old, new));
        }
        Some(pieces)
    }

    /// How many pieces of content the markup made before one, when at most
    /// one rule came first and none later. And whether one did.
    fn place(&self, piece: &SyntaxNode) -> Option<(usize, bool)> {
        let (mut index, mut ruled) = (0, false);
        for expr in self.markup.cast::<ast::Markup>()?.exprs() {
            match expr {
                ast::Expr::SetRule(_) if index == 0 && !ruled => ruled = true,
                ast::Expr::SetRule(_) | ast::Expr::ShowRule(_) => return None,
                // A label goes to the piece before it.
                ast::Expr::Label(_) => {}
                _ if std::ptr::eq(expr.to_untyped(), piece) => return Some((index, ruled)),
                _ => index += 1,
            }
        }
        None
    }
}

/// The children of two nodes from the first that differs to the last. Those
/// that are the same have the same spans, too.
fn differing<'a>(old: &'a SyntaxNode, new: &'a SyntaxNode) -> (&'a [SyntaxNode], &'a [SyntaxNode]) {
    let (old, new) = (old.children().as_slice(), new.children().as_slice());
    let before = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let (old, new) = (&old[before..], &new[before..]);
    let after = old.iter().rev().zip(new.iter().rev()).take_while(|(a, b)| a == b).count();
    (&old[..old.len() - after], &new[..new.len() - after])
}

/// Whether two versions of a piece have the same markers, one after the other:
/// what a label is on. (Whether they tell the same, and from where, shows when
/// they are laid out.)
fn same_markers(old: &SyntaxNode, new: &SyntaxNode) -> bool {
    fn labels<'a>(nodes: &'a [SyntaxNode], out: &mut Vec<&'a str>) {
        for node in nodes {
            match node.kind() {
                SyntaxKind::Label => out.extend(Some(node.leaf_text().trim_start_matches('<')).filter(|label| !names_outward(label))),
                _ => labels(node.children().as_slice(), out),
            }
        }
    }
    let (mut old, mut new) = (std::slice::from_ref(old), std::slice::from_ref(new));
    while let ([a], [b]) = (old, new)
        && a.kind() == b.kind()
        && !a.children().as_slice().is_empty()
    {
        (old, new) = differing(a, b);
    }
    let [mut had, mut has] = [Vec::new(), Vec::new()];
    labels(old, &mut had);
    labels(new, &mut has);
    had == has
}

/// Whether nothing of a piece shows on the page.
fn invisible(content: &Content) -> bool {
    match content.to_packed::<SequenceElem>() {
        Some(sequence) => sequence.children.iter().all(invisible),
        None => content.is::<MetadataElem>() || content.is::<CounterUpdateElem>() || content.is::<SpaceElem>() || content.is::<ParbreakElem>(),
    }
}

/// What a piece of the content is laid out by.
#[derive(Clone)]
struct Setting {
    /// All the styles around it.
    styles: Styles,
    /// The width of its column, and the height of the page between its margins.
    area: Size,
    /// The height of the margin below.
    foot: Abs,
    /// Where Typst is told the piece is, as nothing else is: the same after
    /// every edit.
    home: Location,
}

impl Setting {
    /// That of the `place`th piece of the content block `within`, which the
    /// expression at `span` makes.
    fn of(content: &Content, within: Span, place: (usize, bool), piece: &Content, span: Span) -> Option<Self> {
        let library = library();
        let base = StyleChain::new(&library.styles);
        let target = TargetElem::target.set(Target::Paged).wrap();
        let (styles, page) = styles_around(content, base.chain(&target), within, place, piece)?;
        let (area, foot) = area(StyleChain::new(&page))?;
        // No two pieces that nothing was changed of have the same span.
        Some(Self { styles, area, foot, home: Location::new(hash128(&("piece", span))) })
    }
}

/// The styles around the `place`th piece of the content block `within`, and
/// those around the whole of `within`: the rules in it are nothing to the page
/// it is on.
fn styles_around(content: &Content, styles: StyleChain, within: Span, place: (usize, bool), piece: &Content) -> Option<(Styles, Styles)> {
    if content.span() == within {
        let (index, ruled) = place;
        let there = |content: &Content, styles: StyleChain| {
            let there = content.to_packed::<SequenceElem>()?.children.get(index)?;
            (there == piece && there.label().is_none()).then(|| styles.to_map())
        };
        let around = match content.to_packed::<StyledElem>() {
            Some(styled) if ruled => there(&styled.child, styles.chain(&styled.styles)),
            None if !ruled => there(content, styles),
            _ => None,
        };
        return Some((around?, styles.to_map()));
    }
    if let Some(sequence) = content.to_packed::<SequenceElem>() {
        return sequence.children.iter().find_map(|child| styles_around(child, styles, within, place, piece));
    }
    let styled = content.to_packed::<StyledElem>()?;
    styles_around(&styled.child, styles.chain(&styled.styles), within, place, piece)
}

/// The room a page with these styles has for its content, worked out as Typst
/// does, and the height of the margin below it.
fn area(styles: StyleChain) -> Option<(Size, Abs)> {
    let width = styles.resolve(PageElem::width).unwrap_or(Abs::inf());
    let height = styles.resolve(PageElem::height).unwrap_or(Abs::inf());
    let mut size = Size::new(width, height);
    if styles.get(PageElem::flipped) {
        std::mem::swap(&mut size.x, &mut size.y);
    }
    let mut min = width.min(height);
    if !min.is_finite() {
        min = Paper::A4.width();
    }
    let default = Rel::<Length>::from((2.5 / 21.0) * min);
    let margin = styles.get(PageElem::margin).unwrap_or_default();
    let margin = margin.sides.map(|side| side.and_then(Smart::custom).unwrap_or(default)).resolve(styles).relative_to(size);
    let area = size - margin.sum_by_axis();

    let count = styles.get(PageElem::columns).get();
    let gutter = styles.get(ColumnsElem::gutter).resolve(styles).relative_to(area.x);
    let width = (area.x - gutter * (count - 1) as f64) / count as f64;
    width.is_finite().then_some((Size::new(width, area.y), margin.bottom))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marker_that_comes_or_goes_is_seen() {
        let same = |old: &str, new: &str| same_markers(&typst::syntax::parse(old), &typst::syntax::parse(new));
        let text = r#"#mt-par(st)[#metadata("a") <a>Some words #mt-span(it)[#metadata("b") <b>here]] and"#;
        assert!(same(text, text));
        assert!(same(text, &text.replace("words", "other words")));
        assert!(same(text, &text.replace("(st)", "(st, w: 3pt)")));
        assert!(same(text, &text.replace("here", "#box(width: 2pt)[] here")));
        assert!(!same(text, &text.replace("<b>", "<c>")));
        assert!(!same(text, &text.replace(r#"#metadata("b") <b>"#, "")));
        assert!(!same(text, &text.replace("here", "here #metadata(none) <c>")));
        assert!(!same("[#metadata(1) <a>] [#metadata(1) <b>]", "[#metadata(1) <b>] [#metadata(1) <a>]"));
        // What only the drawing goes by may come and go.
        assert!(same(text, &text.replace("here", "#box[here] <mt-fx-12>")));
        assert!(same("#box[a] <mt-fx-1>", "#box[a] <mt-fx-2>"));
    }
}
