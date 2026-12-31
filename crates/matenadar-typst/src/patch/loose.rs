//! A paragraph with a drop cap. What is set beside the cap and what below it
//! goes by the width of the column (Typst's `layout`). That is a block in the
//! flow like others ([`super::flow`]), but one without a frame of its own on
//! the page: its parts stand in the column's, between two tags.

use typst::foundations::Content;
use typst::introspection::Location;
use typst::layout::{Abs, Frame, LayoutElem};

use super::flow::{HAIR, in_column};
use super::frames::{Items, Place, alike, alike_items, ends, manageable, only_run, relocate, run, same_parts, same_room, same_told, splice};
use super::{Desk, Proofs, Setting, Warned};

/// One of these, all of it in one column, and where it stands.
pub struct Loose {
    setting: Setting,
    /// The frame it is in.
    place: Place,
    /// Its tags there.
    tags: [Location; 2],
    /// What it was, laid out alone.
    alone: Frame,
    /// What Typst warned of when it laid it out.
    warned: Warned,
}

impl Loose {
    /// Where it is, if laying it out alone gives what is there.
    pub fn find(desk: &Desk, setting: Setting, content: &Content) -> Option<Self> {
        let (alone, warned) = lay_out(desk, &setting, content, setting.area.y)?;
        let there = desk.everywhere(std::slice::from_ref(&alone), |pages, frames| only_run(pages, frames[0].items().as_slice(), same_lower))?;
        let (place, tags) = there.into_iter().next()?;
        Some(Self { setting, place, tags, alone, warned })
    }

    /// Puts it as it is now in the place of the one before.
    pub fn renew(&self, desk: &Desk, content: &Content, proofs: &mut Proofs) -> Option<Self> {
        let (alone, warned) = lay_out(desk, &self.setting, content, self.setting.area.y)?;
        // It has as many things in it: Typst takes a frame with few of them
        // apart when it puts it in another one.
        let len = alone.items().len();
        let same = same_room(&self.alone, &alone) && same_parts(&self.alone, &alone) && self.alone.items().len() == len;
        if warned != self.warned || !same {
            return None;
        }
        // With a hair more room than it takes, it is the same. With less than
        // that, the one before was, and this has parts of the same heights.
        if !alike(&alone, &lay_out(desk, &self.setting, content, alone.height() + HAIR)?.0) {
            return None;
        }

        let there = self.place.of(proofs.page(self.place.page))?.clone();
        let items = there.items().as_slice();
        let run = run(items, self.tags)?;
        let (top, foot) = (items[run.start].0, items[run.end - 1].0);
        let mut made = Frame::new(alone.size(), alone.kind());
        made.push_multiple(alone.items().enumerate().map(|(i, (pos, item))| (if i + 1 == len { foot } else { top + *pos }, item.clone())));
        let locations = same_told(&items[run.clone()], made.items().as_slice(), |p, q| p.y == q.y)?;
        relocate(&mut made, &locations);
        crate::effects::apply_to(&mut made, desk.effects);
        let tags = ends(made.items().as_slice())?;
        self.place.put(proofs.change(self.place.page), splice(&there, run, &made));
        Some(Self { setting: self.setting.clone(), place: self.place.clone(), tags, alone, warned })
    }
}

/// Lays it out in its column with some room left, if it fits there.
fn lay_out(desk: &Desk, setting: &Setting, content: &Content, room: Abs) -> Option<(Frame, Warned)> {
    if !content.is::<LayoutElem>() {
        return None;
    }
    let (fragment, warned) = in_column(desk, setting, content, &[room])?;
    let [frame] = <[Frame; 1]>::try_from(fragment.into_frames()).ok()?;
    let items = frame.items().as_slice();
    let fits = frame.height() > Abs::zero() && frame.height() <= room;
    (fits && ends(items).is_some() && manageable(items)).then_some((frame, warned))
}

/// Whether some items are others, only further down. The last tag stands
/// before what comes next, wherever that is.
fn same_lower(there: &Items, wanted: &Items) -> bool {
    let (top, last) = (there[0].0, wanted.len() - 1);
    there.iter().zip(wanted).enumerate().all(|(i, ((p, x), (q, y)))| (i == last || *p == top + *q) && alike_items(x, y))
}
