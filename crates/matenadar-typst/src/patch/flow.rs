//! A block in the flow of a section's text.
//!
//! What follows it stands as it did if the block takes the same room, and
//! breaks where it did when it runs over the end of a column. How much room
//! was left where it starts isn't known: only that it is no less than the
//! block took there, and no more than there is to the foot of the page. So a
//! block has to come out the same with the least and with the most of it.

use std::ops::ControlFlow;

use typst::foundations::Content;
use typst::introspection::{MetadataElem, Tag};
use typst::layout::{Abs, AlignElem, Axes, BlockBody, BlockElem, ColumnsElem, Fragment, Frame, FrameItem, Point, Regions, Size};
use typst::model::{EmphElem, HeadingElem, LinkElem, ParElem, StrongElem};
use typst::text::{HighlightElem, OverlineElem, RawLine, StrikeElem, SubElem, SuperElem, TextItem, UnderlineElem};
use typst::utils::Numeric as _;
use typst::visualize::ImageElem;
use typst_layout::Page;

use super::frames::{Place, alike, manageable, plain, relocate, same_parts, same_room, same_told, search};
use super::{Desk, Proofs, Setting, Warned};

/// What the same heights may differ by when Typst adds them up another way.
pub const HAIR: Abs = Abs::raw(1e-6);

/// A block and where it stands.
pub struct Block {
    setting: Setting,
    block: Content,
    /// The most room there can have been where it starts. Where it goes on,
    /// at the top of a column, that is all of the height.
    room: Abs,
    /// Where it is: in one piece, or in several when it runs over the end of
    /// a column.
    places: Vec<Place>,
    /// What Typst warned of when it laid the block out.
    warned: Warned,
}

impl Block {
    /// Where a block is, if laying it out alone gives what is there.
    pub fn find(desk: &Desk, setting: Setting, block: Content) -> Option<Self> {
        let height = setting.area.y;
        let (alone, warned) = lay_out(desk, &setting, &block, &[height])?;
        // One of no height, or higher than a page, goes by other rules.
        if alone[0].height() <= Abs::zero() || !alone.iter().all(|piece| piece.height() <= height && manageable(piece.items().as_slice())) {
            return None;
        }
        let mut found = Self { setting, block, room: height, places: Vec::new(), warned };
        if let [whole] = alone.as_slice()
            && let Some(places) = desk.everywhere(std::slice::from_ref(whole), |pages, pieces| only_place(pages, &pieces[0]))
        {
            found.places.extend(places.into_iter().next());
            return Some(found);
        }

        // It runs over the end of a column: broken where it is there, it
        // comes out the same with the most room there can have been.
        let start = height_from(desk.pages, opening(&alone[0], Point::zero())?)?;
        let broken = found.lay_out(desk, &found.block, &[start])?;
        if !height.is_finite() || broken.iter().any(|piece| piece.height() > height) || !flows(&found.block, &broken) {
            return None;
        }
        let foot = found.setting.foot;
        let there = desk.everywhere(&broken, |pages, pieces| {
            let places = pieces.iter().map(|piece| only_place(pages, piece)).collect::<Option<Vec<_>>>()?;
            let page = &pages[places[0].page].frame;
            let room = page.height() - foot - places[0].top(page)? + HAIR;
            Some((places, room))
        })?;
        found.room = there.iter().map(|(_, room)| *room).fold(start, Abs::max);
        found.places = there.into_iter().next()?.0;
        same_pieces(&broken, &found.lay_out(desk, &found.block, &[found.room])?, alike).then_some(found)
    }

    /// Puts the block as it is now in the place of the one before.
    pub fn renew(&self, desk: &Desk, block: Content, proofs: &mut Proofs) -> Option<Self> {
        if outside(&self.block)? != outside(&block)? {
            return None;
        }
        let there = self.places.iter().map(|p| p.of(proofs.page(p.page)).cloned()).collect::<Option<Vec<_>>>()?;
        let made = self.lay_out(desk, &block, &[self.room])?;
        if !same_pieces(&there, &made, same_room) || !(made.len() == 1 || flows(&block, &made)) {
            return None;
        }
        // With no more room than it takes, it has to be the same: or with a
        // hair more, if one with parts of the same heights was with less.
        let more = if same_pieces(&there, &made, same_parts) { HAIR } else { Abs::zero() };
        let heights: Vec<Abs> = made.iter().map(|piece| piece.height() + more).collect();
        if heights != [self.room] && !same_pieces(&made, &self.lay_out(desk, &block, &heights)?, alike) {
            return None;
        }
        let mut locations = std::collections::HashMap::new();
        for (old, new) in there.iter().zip(&made) {
            locations.extend(same_told(old.items().as_slice(), new.items().as_slice(), |p, q| p.y == q.y)?);
        }
        for (place, mut frame) in self.places.iter().zip(made) {
            relocate(&mut frame, &locations);
            crate::effects::apply_to(&mut frame, desk.effects);
            place.put(proofs.change(place.page), frame);
        }
        Some(Self { setting: self.setting.clone(), block, room: self.room, places: self.places.clone(), warned: self.warned.clone() })
    }

    /// Lays a block out in this one's place, if there is as much to warn of.
    fn lay_out(&self, desk: &Desk, block: &Content, rooms: &[Abs]) -> Option<Vec<Frame>> {
        let (pieces, warned) = lay_out(desk, &self.setting, block, rooms)?;
        (warned == self.warned).then_some(pieces)
    }
}

/// Lays something out in its column, with `rooms` left of the height of each
/// part of it that it may go through.
pub fn in_column(desk: &Desk, setting: &Setting, content: &Content, rooms: &[Abs]) -> Option<(Fragment, Warned)> {
    let (&first, backlog) = rooms.split_first()?;
    let Size { x: width, y: height } = setting.area;
    let regions = Regions { size: Size::new(width, first), expand: Axes::new(true, false), full: height, backlog, last: Some(height) };
    desk.lay_out(setting, content, regions)
}

/// The same, for a block. Gives the pieces it comes in.
fn lay_out(desk: &Desk, setting: &Setting, block: &Content, rooms: &[Abs]) -> Option<(Vec<Frame>, Warned)> {
    let piece = |frame: Frame| match frame.items().as_slice() {
        [(_, FrameItem::Group(group))] if plain(group) => Some(group.frame.clone()),
        _ => None,
    };
    let (fragment, warned) = in_column(desk, setting, block, rooms)?;
    Some((fragment.into_iter().map(piece).collect::<Option<_>>()?, warned))
}

/// A block, or one aligned, with nothing inside.
pub fn outside(block: &Content) -> Option<Content> {
    let mut outside = block.clone();
    let inner = if outside.is::<AlignElem>() { &mut outside.to_packed_mut::<AlignElem>()?.body } else { &mut outside };
    let body = &mut inner.to_packed_mut::<BlockElem>()?.body;
    matches!(body.as_option(), Some(Some(BlockBody::Content(_)))).then_some(())?;
    body.set(None);
    Some(outside)
}

/// Whether two blocks come in as many pieces, each pair of them the `same`.
fn same_pieces(a: &[Frame], b: &[Frame], same: fn(&Frame, &Frame) -> bool) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
}

/// Whether a block that comes in several pieces is lines, and blocks of
/// lines, one below the other. Where such a one breaks goes only one way with
/// the room it has: what is true of the least and of the most room is true of
/// all in between. Grids and floats go by more rules than that.
fn flows(block: &Content, pieces: &[Frame]) -> bool {
    fn lines(frame: &Frame) -> bool {
        frame.items().all(|(_, item)| match item {
            FrameItem::Group(group) => lines(&group.frame),
            FrameItem::Tag(Tag::Start(element, _)) => {
                element.is::<ParElem>()
                    || element.is::<MetadataElem>()
                    || element.is::<HeadingElem>()
                    || element.is::<LinkElem>()
                    || element.is::<StrongElem>()
                    || element.is::<EmphElem>()
                    || element.is::<UnderlineElem>()
                    || element.is::<OverlineElem>()
                    || element.is::<StrikeElem>()
                    || element.is::<HighlightElem>()
                    || element.is::<SubElem>()
                    || element.is::<SuperElem>()
                    || element.is::<RawLine>()
                    || element.is::<ImageElem>()
            }
            _ => true,
        })
    }
    // Columns are the ones that leave no tag.
    let columns = |c: Content| if c.is::<ColumnsElem>() { ControlFlow::Break(()) } else { ControlFlow::Continue(()) };
    pieces.iter().all(lines) && block.traverse(&mut { columns }).is_continue()
}

/// Where a frame is on the pages, if it is there once.
fn only_place(pages: &[Page], wanted: &Frame) -> Option<Place> {
    let (mut place, mut times) = (None, 0);
    for (page, p) in pages.iter().enumerate() {
        search(&p.frame, &mut |frame, path| {
            let found = alike(frame, wanted);
            if found {
                times += 1;
                place = Some(Place { page, path: path.to_vec() });
            }
            // Nothing in one lower than it can be it.
            found || frame.height() < wanted.height()
        });
    }
    place.filter(|_| times == 1)
}

/// The first text in a frame and where it is, if nothing before it is moved
/// in any other way.
fn opening(frame: &Frame, at: Point) -> Option<(&TextItem, Point)> {
    frame.items().find_map(|(pos, item)| match item {
        FrameItem::Text(text) => Some((text, at + *pos)),
        FrameItem::Group(group) if plain(group) => opening(&group.frame, at + *pos),
        _ => None,
    })
}

/// The height of the one frame on the pages that opens with a text.
fn height_from(pages: &[Page], wanted: (&TextItem, Point)) -> Option<Abs> {
    let (mut height, mut times) = (None, 0);
    for page in pages {
        search(&page.frame, &mut |frame, _| {
            let found = opening(frame, Point::zero()) == Some(wanted);
            if found {
                times += 1;
                height = Some(frame.height());
            }
            found
        });
    }
    height.filter(|_| times == 1)
}
