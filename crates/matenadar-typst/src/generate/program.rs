//! A document's program, in parts: the design's, and one for each stretch of
//! the content that is written to a file of its own. A part knows what it was
//! written from, and serves the next program too for as long as that stays
//! the same, so an edit writes only the part it is in again.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::sync::{Arc, OnceLock};

use matenadar_model::figures::{self, NumberedParts};
use matenadar_model::{Design, Document, Item, walk};
use typst::foundations::Bytes;
use typst::syntax::FileId;

use super::map::SourceMap;
use super::names::Names;
use super::typ::str_lit;
use super::{Flowing, Gen, Generated, GeneratedFile, Widths};
use crate::blur::ShadowSpec;
use crate::effects::Effect;
use crate::glyphs::ImageInfo;
use crate::lazy_images::LazyImageSpec;
use crate::world::{Files, Fonts, Virtual, source_file_id};

pub(crate) struct Program {
    pub main: String,
    /// What `main.typ` starts with, before the content's files.
    opening: String,
    design: Chunk,
    chunks: Vec<Chunk>,
    /// What all the parts refer to.
    pub extras: Arc<Extras>,
    pub problems: Vec<String>,
    names: Arc<Names>,
    widths: Widths,
    /// The habits of the design and of each item of the content.
    design_habits: Habits,
    habits: Vec<Habits>,
    /// Where each file is among the chunks (none for the design's).
    places: OnceLock<HashMap<FileId, Option<usize>>>,
}

/// A file of the program.
struct Chunk {
    /// A hash of its first item's id, which its path is made from.
    tag: u64,
    path: Arc<str>,
    file: FileId,
    part: Arc<Part>,
}

/// What was written to a file, and all it was written from besides the
/// document's words.
struct Part {
    /// The items of the content it holds.
    items: Range<usize>,
    /// What the parts before it had left set.
    before: Flowing,
    after: Flowing,
    /// The numbers and labels of its figures.
    numbers: Vec<(String, String)>,
    /// The files it looked at, as they were then.
    asked: HashMap<String, u128>,
    source: String,
    map: SourceMap,
    problems: Vec<String>,
    extras: Extras,
}

impl Part {
    /// Whether the same would be written again after `before`.
    fn holds(&self, before: &Flowing, numbers: &[(String, String)], files: &Files) -> bool {
        self.before == *before && self.numbers == numbers && self.asked.iter().all(|(path, &stamp)| files.stamp(path) == stamp)
    }
}

/// What the source refers to besides itself, by keys made from the contents.
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Extras {
    pub effects: HashMap<u64, Effect>,
    pub overflows: HashMap<u64, (String, f64)>,
    pub lazy_images: HashMap<u128, LazyImageSpec>,
    pub lazy_shadows: HashMap<u128, ShadowSpec>,
    pub virt_keys: HashSet<String>,
}

impl Extras {
    fn add(&mut self, other: &Self) {
        for (&key, effect) in &other.effects {
            self.effects.entry(key).or_insert_with(|| effect.clone());
        }
        self.overflows.extend(other.overflows.iter().map(|(&k, v)| (k, v.clone())));
        self.lazy_images.extend(other.lazy_images.iter().map(|(&k, v)| (k, v.clone())));
        self.lazy_shadows.extend(other.lazy_shadows.iter().map(|(&k, v)| (k, v.clone())));
        self.virt_keys.extend(other.virt_keys.iter().cloned());
    }
}

/// What one part of the document may have that changes how all of it is written.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Habits {
    /// Letter-spaced text.
    pub tracked: bool,
    /// A figure that is a full-bleed plate.
    pub bleed_plates: bool,
}

impl Habits {
    fn of_design(design: &Design) -> Self {
        Self { tracked: walk::design_has_tracking(design), bleed_plates: walk::design_has_bleed_plates(design) }
    }

    fn of(item: &Item) -> Self {
        Self { tracked: walk::item_has_tracking(item), bleed_plates: walk::item_has_bleed_plates(item) }
    }

    fn or(self, other: Self) -> Self {
        Self { tracked: self.tracked || other.tracked, bleed_plates: self.bleed_plates || other.bleed_plates }
    }
}

/// The document's files, as a part of the program asks for them: each file
/// it depends on is noted, with what it is at the time.
pub(crate) struct Assets<'a> {
    files: &'a Files,
    asked: RefCell<HashMap<String, u128>>,
}

impl<'a> Assets<'a> {
    pub fn of(files: &'a Files) -> Self {
        Self { files, asked: RefCell::default() }
    }

    fn note(&self, path: &str) {
        let path = path.trim_start_matches('/');
        let mut asked = self.asked.borrow_mut();
        if !asked.contains_key(path) {
            asked.insert(path.to_string(), self.files.stamp(path));
        }
    }

    pub fn exists(&self, path: &str) -> bool {
        self.note(path);
        self.files.exists(path)
    }

    pub fn read(&self, path: &str) -> Option<Bytes> {
        self.note(path);
        self.files.read(path)
    }

    pub fn version(&self, path: &str) -> Option<u128> {
        self.note(path);
        self.files.version(path)
    }

    pub fn header_info(&self, path: &str) -> Option<ImageInfo> {
        self.note(path);
        self.files.header_info(path)
    }
}

impl Program {
    pub fn new(doc: &Document, fonts: &Fonts, virt: &Virtual, files: &Files) -> Self {
        Self::write(doc, fonts, virt, files, Widths::default(), None)
    }

    /// The program of the document after a change: to these items of its
    /// content alone, each still in its place, or (`None`) to any of it.
    pub fn next(&self, doc: &Document, fonts: &Fonts, virt: &Virtual, files: &Files, touched: Option<&BTreeSet<usize>>) -> Self {
        Self::write(doc, fonts, virt, files, self.widths.clone(), touched.map(|t| (self, t)))
    }

    fn write(doc: &Document, fonts: &Fonts, virt: &Virtual, files: &Files, widths: Widths, last: Option<(&Self, &BTreeSet<usize>)>) -> Self {
        let last = last.filter(|(p, _)| p.habits.len() == doc.content.len());
        let untouched = |i: usize| last.is_some_and(|(_, touched)| !touched.contains(&i));
        let names = last.map_or_else(|| Arc::new(Names::of(&doc.design)), |(p, _)| p.names.clone());

        // What the parts share.
        let design_habits = last.map_or_else(|| Habits::of_design(&doc.design), |(p, _)| p.design_habits);
        let habits: Vec<Habits> = match last {
            Some((p, _)) => p.habits.iter().zip(&doc.content).enumerate().map(|(i, (h, item))| if untouched(i) { *h } else { Habits::of(item) }).collect(),
            None => doc.content.iter().map(Habits::of).collect(),
        };
        let shared = habits.iter().fold(design_habits, |all, h| all.or(*h));
        let last = last.map(|(p, _)| p).filter(|p| p.habits.iter().fold(p.design_habits, |all, h| all.or(*h)) == shared);

        let NumberedParts { masters: in_masters, items: in_items } = figures::numbered_parts(doc);
        let number = |n: &figures::Numbered| (n.number.clone(), n.label.clone());
        let fig_numbers = in_masters.iter().chain(in_items.iter().flatten()).map(|n| (figures::key(n.figure), number(n))).collect();
        let mut g = Gen::new(doc, fonts, virt, files, names.clone(), widths.clone(), shared, fig_numbers);

        // The design's file (styles, spans, masters), and the start of `main.typ`.
        let numbers: Vec<_> = in_masters.iter().map(number).collect();
        let (design, opening) = match last.filter(|p| p.design.part.holds(&Flowing::default(), &numbers, files)) {
            Some(p) => (p.design.part.clone(), p.opening.clone()),
            None => {
                let mut opening = String::new();
                let part = g.part(0..0, numbers, |g| {
                    g.design();
                    opening = g.opening();
                });
                (Arc::new(part), opening)
            }
        };
        g.flowing = design.after.clone();
        let design = Chunk { tag: 0, path: "/@src/design.typ".into(), file: last.map_or_else(|| source_file_id("/@src/design.typ"), |p| p.design.file), part: design };

        // The content's files. Each stretch keeps its path as long as its
        // first item keeps its id, wherever it goes.
        let stretches = stretches(&doc.content);
        let tags: Vec<u64> = stretches.iter().map(|items| typst::utils::hash128(doc.content[items.start].id()) as u64).collect();
        let named_alike = last.filter(|p| p.chunks.iter().map(|c| c.tag).eq(tags.iter().copied()));
        let mut used: HashSet<Arc<str>> = HashSet::new();
        let mut main = String::with_capacity(opening.len() + 96 * stretches.len());
        main.push_str(&opening);
        let mut chunks = Vec::with_capacity(stretches.len());
        for (i, (items, tag)) in stretches.into_iter().zip(tags).enumerate() {
            let (path, file) = match named_alike {
                Some(p) => (p.chunks[i].path.clone(), p.chunks[i].file),
                None => {
                    let mut path: Arc<str> = format!("/@src/item-{tag:016x}.typ").into();
                    let mut suffix = 1usize;
                    while !used.insert(path.clone()) {
                        path = format!("/@src/item-{tag:016x}-{suffix}.typ").into();
                        suffix += 1;
                    }
                    let file = source_file_id(&path);
                    (path, file)
                }
            };
            let numbers: Vec<_> = in_items.get(items.clone()).unwrap_or_default().iter().flatten().map(number).collect();
            let kept = last
                .filter(|_| items.clone().all(untouched))
                .and_then(|p| {
                    let at = p.chunks.binary_search_by_key(&items.start, |c| c.part.items.start).ok()?;
                    Some(&p.chunks[at].part)
                })
                .filter(|part| part.items == items && part.holds(&g.flowing, &numbers, files));
            let part = match kept {
                Some(part) => part.clone(),
                None => Arc::new(g.part(items.clone(), numbers, |g| g.items(&doc.content[items.clone()], tag))),
            };
            g.flowing = part.after.clone();
            // Breaks between files are here, so that moving an item leaves the others' files as they are.
            push_break(&mut main, items.start, &doc.content[items.start]);
            main.push_str(&format!("#include {}\n", str_lit(&path)));
            chunks.push(Chunk { tag, path, file, part });
        }

        let parts = || std::iter::once(&design).chain(&chunks).map(|c| &c.part);
        let same = |p: &&Self| p.chunks.len() == chunks.len() && p.parts().zip(parts()).all(|(a, b)| Arc::ptr_eq(a, b) || a.extras == b.extras);
        let extras = last.filter(same).map(|p| p.extras.clone()).unwrap_or_else(|| {
            let mut all = Extras::default();
            parts().for_each(|part| all.add(&part.extras));
            Arc::new(all)
        });
        let mut problems: Vec<String> = Vec::new();
        for problem in parts().flat_map(|part| &part.problems) {
            if !problems.contains(problem) {
                problems.push(problem.clone());
            }
        }
        Self { main, opening, design, chunks, extras, problems, names, widths, design_habits, habits, places: OnceLock::new() }
    }

    fn parts(&self) -> impl Iterator<Item = &Arc<Part>> {
        self.chunks().map(|c| &c.part)
    }

    /// The files besides `main.typ`, the design's first.
    fn chunks(&self) -> impl Iterator<Item = &Chunk> {
        std::iter::once(&self.design).chain(&self.chunks)
    }

    /// The text of each file besides `main.typ`.
    pub fn sources(&self) -> impl Iterator<Item = (FileId, &str)> {
        self.chunks().map(|c| (c.file, c.part.source.as_str()))
    }

    /// The files of this program that `last` had otherwise or not at all;
    /// `None` when the two don't have the same files.
    pub fn new_sources(&self, last: &Self) -> Option<impl Iterator<Item = (FileId, &str)>> {
        let same_files = self.chunks.len() == last.chunks.len() && self.chunks().zip(last.chunks()).all(|(a, b)| a.file == b.file);
        same_files.then(|| self.chunks().zip(last.chunks()).filter(|(a, b)| !Arc::ptr_eq(&a.part, &b.part)).map(|(c, _)| (c.file, c.part.source.as_str())))
    }

    /// Which node is where in each file besides `main.typ`.
    pub fn maps(&self) -> impl Iterator<Item = (FileId, &SourceMap)> {
        self.chunks().map(|c| (c.file, &c.part.map))
    }

    /// Which node is where in a file (nothing for `main.typ`, which has none).
    pub fn map_for(&self, file: FileId) -> Option<&SourceMap> {
        let places = self.places.get_or_init(|| {
            let chunks = self.chunks.iter().enumerate().map(|(i, c)| (c.file, Some(i)));
            chunks.chain([(self.design.file, None)]).collect()
        });
        let chunk = places.get(&file)?.map_or(&self.design, |i| &self.chunks[i]);
        Some(&chunk.part.map)
    }

    pub fn generated(&self) -> Generated {
        let files = self.chunks().map(|c| GeneratedFile { id: c.file, path: c.path.to_string(), source: c.part.source.clone(), map: SourceMap::default() });
        let maps = self.maps().map(|(file, map)| (file, map.clone())).chain([(source_file_id("main.typ"), SourceMap::default())]);
        let extras = (*self.extras).clone();
        Generated {
            main: self.main.clone(),
            files: files.collect(),
            maps: maps.collect(),
            problems: self.problems.clone(),
            effects: extras.effects,
            overflows: extras.overflows,
            lazy_images: extras.lazy_images,
            lazy_shadows: extras.lazy_shadows,
            virt_keys: extras.virt_keys,
        }
    }

    /// Where this program and one written from nothing would differ.
    pub fn differs_from(&self, other: &Self) -> Option<String> {
        if self.main != other.main {
            return Some("main.typ".into());
        }
        let mut pairs = self.chunks().zip(other.chunks());
        if let Some((a, _)) = pairs.find(|(a, b)| a.path != b.path || a.part.source != b.part.source || format!("{:?}", a.part.map) != format!("{:?}", b.part.map)) {
            return Some(a.path.to_string());
        }
        if *self.extras != *other.extras {
            return Some("what the program refers to".into());
        }
        (self.problems != other.problems).then(|| "the problems".into())
    }
}

/// The content in stretches that each get a file: a section with those that
/// continue its pages, or any other item alone.
fn stretches(content: &[Item]) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::with_capacity(content.len());
    // The master of the section the last stretch starts with.
    let mut open: Option<&str> = None;
    for (i, item) in content.iter().enumerate() {
        match item {
            Item::Section(s) if s.start.as_deref() == Some("continue") && open == Some(s.master.as_str()) => {
                out.last_mut().expect("a stretch is open").end = i + 1;
                continue;
            }
            Item::Section(s) => open = Some(&s.master),
            _ => open = None,
        }
        out.push(i..i + 1);
    }
    out
}

/// The page break before an item that starts a file.
fn push_break(main: &mut String, index: usize, item: &Item) {
    let start = match item {
        Item::Section(s) => s.start.as_deref(),
        Item::Page(p) => p.start.as_deref(),
        Item::Spread(_) => Some("verso"),
    };
    // The first page is a recto; to open on a verso, it is left blank.
    main.push_str(match (index, start) {
        (0, Some("verso")) => "#pagebreak(to: \"even\")\n",
        (0, _) => "",
        (_, Some("recto")) => "#pagebreak(weak: true, to: \"odd\")\n",
        (_, Some("verso")) => "#pagebreak(weak: true, to: \"even\")\n",
        _ => "",
    });
}

impl<'a> Gen<'a> {
    /// What `write` writes, as a part of the program.
    fn part(&mut self, items: Range<usize>, numbers: Vec<(String, String)>, write: impl FnOnce(&mut Self)) -> Part {
        let before = self.flowing.clone();
        write(self);
        let source = self.out.as_str().to_string();
        self.out.clear();
        Part {
            items,
            before,
            after: self.flowing.clone(),
            numbers,
            asked: self.assets.asked.take(),
            source,
            map: std::mem::take(&mut self.map).finish(),
            problems: std::mem::take(&mut self.problems),
            extras: std::mem::take(&mut self.extras),
        }
    }
}
