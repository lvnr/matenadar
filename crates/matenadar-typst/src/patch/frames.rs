//! Finding, comparing and changing what is in a laid-out frame.

use std::collections::HashMap;
use std::ops::Range;

use typst::foundations::{Content, Label};
use typst::introspection::{CounterUpdateElem, Location, MetadataElem, StateUpdateElem, Tag};
use typst::layout::{Abs, Frame, FrameItem, GroupItem, Point, Transform};
use typst::model::{FootnoteElem, ParLineMarker};
use typst_layout::Page;

/// How many frames deep a piece can be on its page: in the page's, one around
/// the columns and what floats over them, the columns', and the same for one
/// column.
const LEVELS: usize = 5;

/// What a frame has in it, and where.
pub type Items = [(Point, FrameItem)];

/// Where a frame is.
#[derive(Clone)]
pub struct Place {
    pub page: usize,
    /// Which item of the page's frame it is in, which of that one's, and so on.
    pub path: Vec<usize>,
}

impl Place {
    /// The frame, of a page.
    pub fn of<'a>(&self, page: &'a Frame) -> Option<&'a Frame> {
        self.path.iter().try_fold(page, |frame, &at| match frame.items().as_slice().get(at)? {
            (_, FrameItem::Group(group)) => Some(&group.frame),
            _ => None,
        })
    }

    /// How far down its page the frame starts.
    pub fn top(&self, page: &Frame) -> Option<Abs> {
        let mut top = Abs::zero();
        self.path.iter().try_fold(page, |frame, &at| match frame.items().as_slice().get(at)? {
            (pos, FrameItem::Group(group)) => {
                top += pos.y;
                Some(&group.frame)
            }
            _ => None,
        })?;
        Some(top)
    }

    /// Puts another frame there.
    pub fn put(&self, page: &mut Frame, new: Frame) {
        fn put(frame: &mut Frame, path: &[usize], new: Frame) {
            let Some((&first, rest)) = path.split_first() else {
                *frame = new;
                return;
            };
            let mut new = Some(new);
            let mut at = 0;
            frame.retain(|item| {
                if at == first
                    && let FrameItem::Group(group) = item
                    && let Some(new) = new.take()
                {
                    put(&mut group.frame, rest, new);
                }
                at += 1;
                true
            });
        }
        put(page, &self.path, new);
    }
}

/// Looks through a page's frame and the groups in it that a piece can be in.
/// `done` is given each with the path to it, and says if there is no need to
/// look inside.
pub fn search(page: &Frame, done: &mut dyn FnMut(&Frame, &[usize]) -> bool) {
    fn go(frame: &Frame, path: &mut Vec<usize>, done: &mut dyn FnMut(&Frame, &[usize]) -> bool) {
        if done(frame, path) || path.len() == LEVELS {
            return;
        }
        for (i, (_, item)) in frame.items().enumerate() {
            if let FrameItem::Group(group) = item
                && plain(group)
            {
                path.push(i);
                go(&group.frame, path, done);
                path.pop();
            }
        }
    }
    go(page, &mut Vec::new(), done);
}

/// Whether a group is only a frame in another.
pub fn plain(group: &GroupItem) -> bool {
    group.transform == Transform::identity() && group.clip.is_none() && group.label.is_none() && group.parent.is_none()
}

/// The locations of the tags that some items start and end with.
pub fn ends(items: &Items) -> Option<[Location; 2]> {
    match items {
        [(_, FrameItem::Tag(Tag::Start(first, _))), .., (_, FrameItem::Tag(Tag::End(last, ..)))] => Some([first.location()?, *last]),
        _ => None,
    }
}

/// The items from one tag to another.
pub fn run(items: &Items, [first, last]: [Location; 2]) -> Option<Range<usize>> {
    let start = items.iter().position(|(_, item)| matches!(item, FrameItem::Tag(Tag::Start(e, _)) if e.location() == Some(first)))?;
    let len = items[start..].iter().position(|(_, item)| matches!(item, FrameItem::Tag(Tag::End(l, ..)) if *l == last))? + 1;
    Some(start..start + len)
}

/// Where on the pages some items stand in a row, the `same` ones, if that is
/// so once: the frame, and the tags they start and end with.
pub fn only_run(pages: &[Page], wanted: &Items, same: fn(&Items, &Items) -> bool) -> Option<(Place, [Location; 2])> {
    let (mut found, mut times) = (None, 0);
    for (page, p) in pages.iter().enumerate() {
        search(&p.frame, &mut |frame, path| {
            for there in frame.items().as_slice().windows(wanted.len()) {
                if same(there, wanted) {
                    times += 1;
                    found = ends(there).map(|tags| (Place { page, path: path.to_vec() }, tags));
                }
            }
            // The content of a page is its frame, or one in that.
            !path.is_empty()
        });
    }
    found.filter(|_| times == 1)
}

/// A frame with what is in another in the place of some of its items.
pub fn splice(frame: &Frame, run: Range<usize>, new: &Frame) -> Frame {
    let items = frame.items().as_slice();
    let mut out = Frame::new(frame.size(), frame.kind());
    if frame.has_baseline() {
        out.set_baseline(frame.baseline());
    }
    out.push_multiple(items[..run.start].iter().chain(new.items()).chain(&items[run.end..]).cloned());
    out
}

/// Whether a frame takes the very room of another, for all that is around it.
pub fn same_room(a: &Frame, b: &Frame) -> bool {
    a.size() == b.size() && a.has_baseline() == b.has_baseline() && a.baseline() == b.baseline() && a.is_empty() == b.is_empty()
}

/// Whether the frames in two frames, and in those, are as high and stand
/// where the others do.
pub fn same_parts(a: &Frame, b: &Frame) -> bool {
    fn parts(frame: &Frame) -> impl Iterator<Item = (Abs, &Frame)> {
        frame.items().filter_map(|(pos, item)| match item {
            FrameItem::Group(group) => Some((pos.y, &group.frame)),
            _ => None,
        })
    }
    a.height() == b.height() && parts(a).count() == parts(b).count() && parts(a).zip(parts(b)).all(|((p, x), (q, y))| p == q && same_parts(x, y))
}

/// Whether two frames are the same but for the locations of what they tell.
pub fn alike(a: &Frame, b: &Frame) -> bool {
    let (x, y) = (a.items().as_slice(), b.items().as_slice());
    if !same_room(a, b) || a.kind() != b.kind() || x.len() != y.len() {
        return false;
    }
    std::ptr::eq(x, y) || x.iter().zip(y).all(|((p, x), (q, y))| p == q && alike_items(x, y))
}

pub fn alike_items(a: &FrameItem, b: &FrameItem) -> bool {
    match (a, b) {
        (FrameItem::Group(a), FrameItem::Group(b)) => {
            a.transform == b.transform && a.clip == b.clip && a.label == b.label && a.parent == b.parent && alike(&a.frame, &b.frame)
        }
        (FrameItem::Text(a), FrameItem::Text(b)) => a == b,
        (FrameItem::Shape(a, x), FrameItem::Shape(b, y)) => a == b && x == y,
        (FrameItem::Image(a, x, s), FrameItem::Image(b, y, t)) => a == b && x == y && s == t,
        (FrameItem::Link(a, x), FrameItem::Link(b, y)) => a == b && x == y,
        (FrameItem::Tag(Tag::Start(a, x)), FrameItem::Tag(Tag::Start(b, y))) => a == b && a.label() == b.label() && x == y,
        (FrameItem::Tag(Tag::End(_, _, x)), FrameItem::Tag(Tag::End(_, _, y))) => x == y,
        _ => false,
    }
}

/// Whether a label is for what comes after the layout ([`crate::effects`] and
/// [`crate::check`]). The program asks about none of these.
fn outward(label: Label) -> bool {
    names_outward(&label.resolve())
}

/// The same, by the label's name.
pub fn names_outward(label: &str) -> bool {
    ["mt-fx-", "mt-ov-", "mt-overflow"].iter().any(|start| label.starts_with(start))
}

/// Every element that tells the document about itself, with where it is.
fn told<'a>(items: &'a Items, ts: Transform, out: &mut Vec<(&'a Content, Point)>) {
    for (pos, item) in items {
        match item {
            FrameItem::Group(group) => {
                let ts = ts.pre_concat(Transform::translate(pos.x, pos.y)).pre_concat(group.transform);
                told(group.frame.items().as_slice(), ts, out);
            }
            FrameItem::Tag(Tag::Start(element, _)) => out.push((element, pos.transform(ts))),
            _ => {}
        }
    }
}

/// Whether what a piece has in it matters to the rest of the document only
/// through its size and the markers it leaves.
pub fn manageable(items: &Items) -> bool {
    items.iter().all(|(_, item)| match item {
        FrameItem::Group(group) => group.label.is_none_or(outward) && group.parent.is_none() && manageable(group.frame.items().as_slice()),
        FrameItem::Tag(Tag::Start(element, _)) => {
            let counted = element.is::<FootnoteElem>()
                || element.is::<CounterUpdateElem>()
                || element.is::<StateUpdateElem>()
                || element.is::<ParLineMarker>();
            !counted && (element.label().is_none_or(outward) || element.is::<MetadataElem>())
        }
        _ => true,
    })
}

/// Whether a piece tells the document what the one before it did, with its
/// markers `still` where they were. Gives the locations of those, and of the
/// old ones they stand for.
pub fn same_told(old: &Items, new: &Items, still: fn(Point, Point) -> bool) -> Option<HashMap<Location, Location>> {
    if !manageable(new) {
        return None;
    }
    let markers = |items| {
        let mut all = Vec::new();
        told(items, Transform::identity(), &mut all);
        all.retain(|(element, _)| element.label().is_some_and(|label| !outward(label)));
        all
    };
    let (old, new) = (markers(old), markers(new));
    if old.len() != new.len() {
        return None;
    }
    let mut places = HashMap::new();
    for ((a, p), (b, q)) in old.into_iter().zip(new) {
        // A margin note stands level with its anchor.
        let anchor = a.label().is_some_and(|l| l.resolve().as_str().starts_with("mt-a-"));
        if a.label() != b.label() || a != b || !still(p, q) || (anchor && p != q) {
            return None;
        }
        places.insert(b.location()?, a.location()?);
    }
    Some(places)
}

/// Gives markers the locations of those they stand for: links lead there.
pub fn relocate(frame: &mut Frame, places: &HashMap<Location, Location>) {
    fn concerns(frame: &Frame, places: &HashMap<Location, Location>) -> bool {
        frame.items().any(|(_, item)| match item {
            FrameItem::Group(group) => concerns(&group.frame, places),
            FrameItem::Tag(tag) => places.contains_key(&tag.location()),
            _ => false,
        })
    }
    if places.is_empty() || !concerns(frame, places) {
        return;
    }
    frame.retain(|item| {
        match item {
            FrameItem::Group(group) => relocate(&mut group.frame, places),
            FrameItem::Tag(Tag::Start(element, _)) => {
                if let Some(&place) = element.location().and_then(|l| places.get(&l)) {
                    element.set_location(place);
                }
            }
            FrameItem::Tag(Tag::End(location, ..)) => {
                if let Some(&place) = places.get(location) {
                    *location = place;
                }
            }
            _ => {}
        }
        true
    });
}
