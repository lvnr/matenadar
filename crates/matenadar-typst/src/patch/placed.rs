//! An element placed on a page, away from the flow of any text: nothing else
//! there depends on where it is or how much room it takes. What it draws
//! stands in the frame of the page's content between the tags that Typst
//! puts around it.

use typst::foundations::{Content, ContextElem, SequenceElem, Smart, StyleChain};
use typst::introspection::{Location, MetadataElem, Tag};
use typst::layout::{Abs, Alignment, Frame, FrameItem, HAlignment, PlaceElem, Regions, VAlignment};
use typst::model::ParbreakElem;
use typst::syntax::FileId;
use typst::text::SpaceElem;
use typst::utils::Numeric as _;

use super::frames::{Items, Place, alike_items, ends, manageable, only_run, relocate, run, same_told, splice};
use super::{Desk, Proofs, Setting, Warned};

/// Typst takes a frame with no more than this many things in it apart when it
/// puts it in another one.
const FEW: usize = 5;

/// An element, and where it is. It may come with others, like its shadow or a
/// check that its words fit: with whatever one piece of the page's content
/// makes.
pub struct Placed {
    setting: Setting,
    /// The frame it is in.
    place: Place,
    /// Its tags there: of the first thing it starts, and of the last it ends.
    tags: [Location; 2],
    /// What Typst warned of when it laid the element out.
    warned: Warned,
}

impl Placed {
    /// Puts an element in the place of another, if laying that out alone gives
    /// what is there.
    pub fn replace(desk: &Desk, setting: Setting, old: &Content, new: &Content, proofs: &mut Proofs) -> Option<Self> {
        // Where the old one is only matters if the new one can go there.
        let made = lay_out(desk, &setting, new)?;
        Self::find(desk, setting, old)?.put(desk, made, proofs)
    }

    /// Where an element is, if laying it out alone gives what is there.
    fn find(desk: &Desk, setting: Setting, element: &Content) -> Option<Self> {
        let (alone, warned) = lay_out(desk, &setting, element)?;
        let same = |there: &Items, wanted: &Items| there.iter().zip(wanted).all(|((p, x), (q, y))| p == q && alike_items(x, y));
        let there = desk.everywhere(&[alone], |pages, frames| only_run(pages, frames[0].items().as_slice(), same))?;
        let (place, tags) = there.into_iter().next()?;
        Some(Self { setting, place, tags, warned })
    }

    /// Puts the element as it is now in the place of the one before.
    pub fn renew(&self, desk: &Desk, element: &Content, proofs: &mut Proofs) -> Option<Self> {
        self.put(desk, lay_out(desk, &self.setting, element)?, proofs)
    }

    fn put(&self, desk: &Desk, (mut made, warned): (Frame, Warned), proofs: &mut Proofs) -> Option<Self> {
        if warned != self.warned {
            return None;
        }
        let there = self.place.of(proofs.page(self.place.page))?.clone();
        let items = there.items().as_slice();
        let run = run(items, self.tags)?;
        // Whatever this one draws, the page has to have more than a few
        // things on it: two tags for each of its pieces.
        let others = items[..run.start].iter().chain(&items[run.end..]);
        if 2 + 2 * others.filter(|(_, item)| starts_piece(item, desk.file)).count() <= FEW {
            return None;
        }
        let locations = same_told(&items[run.clone()], made.items().as_slice(), |_, _| true)?;
        relocate(&mut made, &locations);
        crate::effects::apply_to(&mut made, desk.effects);
        let tags = ends(made.items().as_slice())?;
        self.place.put(proofs.change(self.place.page), splice(&there, run, &made));
        Some(Self { setting: self.setting.clone(), place: self.place.clone(), tags, warned })
    }
}

/// Lays an element out on a page of its own.
fn lay_out(desk: &Desk, setting: &Setting, element: &Content) -> Option<(Frame, Warned)> {
    if !placeable(element) {
        return None;
    }
    let area = setting.area;
    let regions = Regions { size: area, expand: area.map(Abs::is_finite), full: area.y, backlog: &[], last: None };
    let (fragment, warned) = desk.lay_out(setting, element, regions)?;
    let [frame] = <[Frame; 1]>::try_from(fragment.into_frames()).ok()?;
    let items = frame.items().as_slice();
    (ends(items).is_some() && only_placed(items) && manageable(items)).then_some((frame, warned))
}

/// Whether some content can be nothing but placed elements.
fn placeable(content: &Content) -> bool {
    match content.to_packed::<SequenceElem>() {
        Some(sequence) => sequence.children.iter().all(placeable),
        None => {
            content.is::<PlaceElem>()
                || content.is::<ContextElem>()
                || content.is::<MetadataElem>()
                || content.is::<SpaceElem>()
                || content.is::<ParbreakElem>()
        }
    }
}

/// Whether everything drawn is placed, from the top left corner. What isn't
/// would be moved by what comes before it.
fn only_placed(items: &Items) -> bool {
    let mut within = None;
    items.iter().all(|(_, item)| match item {
        FrameItem::Tag(Tag::Start(element, _)) if within.is_none() => {
            let Some(place) = element.to_packed::<PlaceElem>() else { return true };
            within = element.location();
            let unset = StyleChain::default();
            let corner = Alignment::Both(HAlignment::Left, VAlignment::Top);
            within.is_some() && !place.float.get(unset) && place.alignment.get(unset) == Smart::Custom(corner)
        }
        FrameItem::Tag(Tag::End(location, ..)) => {
            within = within.filter(|placed| placed != location);
            true
        }
        FrameItem::Tag(_) => true,
        _ => within.is_some(),
    })
}

/// Whether an item is the tag of something a page's own content has on it:
/// that comes from the file of the page, or marks where the page starts or
/// ends. What is behind and in front of every page of a kind does neither.
fn starts_piece(item: &FrameItem, file: FileId) -> bool {
    let FrameItem::Tag(Tag::Start(element, _)) = item else { return false };
    element.span().id() == Some(file) || element.label().is_some_and(|label| ["mt-sec", "mt-end"].contains(&label.resolve().as_str()))
}
