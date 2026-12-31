use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use matenadar_model::ops::Draft;
use matenadar_model::{Document, Op};
use serde::Serialize;
use typst::foundations::Label;
use typst::introspection::Introspector;
use typst::layout::{Abs, Frame, FrameItem, Point, Size as TypstSize, Transform};
use typst::syntax::FileId;
use typst::text::TextItem;
use typst::utils::PicoStr;
use typst_layout::{Page, PagedDocument, PagedIntrospector};

use crate::compile::{Compiled, Layout};
use crate::generate::{Generated, Program, generate};
use crate::patch::Patcher;
use crate::world::{Files, FilesRead, Followed, Fonts, MtWorld, SourceSnapshot, Virtual};

/// Cached location of a Typst syntax span inside one of our generated source files.
#[derive(Clone, Copy, Debug)]
pub struct SpanLoc {
    pub file: FileId,
    pub offset: usize,
    pub len: usize,
    pub is_text: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EngineError(pub String);

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EngineError {}

/// What an operation changed.
#[derive(Debug, Serialize)]
pub struct Change {
    pub inverse: Op,
    /// 1-based numbers of pages whose layout differs, including new pages.
    pub changed_pages: Vec<usize>,
    pub page_count: usize,
    #[serde(serialize_with = "ms")]
    pub compile: Duration,
}

/// What a list of operations, applied together, changed.
#[derive(Debug, Serialize)]
pub struct Changes {
    /// The operations that undo them, in the order to apply them.
    pub inverses: Vec<Op>,
    pub changed_pages: Vec<usize>,
    pub page_count: usize,
    #[serde(serialize_with = "ms")]
    pub compile: Duration,
}

/// A page's geometry, in points from the trim's top-left corner.
#[derive(Clone, Debug, Serialize)]
pub struct PageInfo {
    pub page: usize,
    /// The page number as printed.
    pub label: String,
    /// `recto` (odd pages, on the right) or `verso`.
    pub side: &'static str,
    /// The section or page it belongs to, and that item's master.
    pub item: Option<String>,
    pub master: Option<String>,
    pub trim: Size,
    pub bleed: Sides,
    /// The master's margins (the text area's distance from the trim).
    pub margins: Option<Margins>,
    /// Speaker notes from the owning page, section, or spread (omitted from renders).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// An in-memory file attachment passed programmatically to [`Session::pdf_with_options`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PdfAttachmentData {
    /// Filename stored inside the PDF (e.g. `"factur-x.xml"`).
    pub name: String,
    /// Raw file bytes.
    pub data: Vec<u8>,
    /// Optional MIME type (e.g. `"text/xml"`, `"application/xml"`).
    pub mime: Option<String>,
    pub description: Option<String>,
    /// `"data"`, `"source"`, `"alternative"`, `"supplement"`, or `"unspecified"`.
    pub relationship: Option<String>,
}

/// Options for [`Session::pdf_with_options`]. Unset fields inherit from the
/// document's `pdf` and `print` configuration.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PdfOptions {
    /// PDF standards to enforce (e.g. `["a-3b"]`, `["a-2b"]`, `["ua-1"]`, `["1.7"]`).
    pub standards: Vec<String>,
    /// Emit tagged PDF structure (`None` inherits `doc.pdf.tagged`, default `true`).
    pub tagged: Option<bool>,
    /// Extra programmatic in-memory attachments merged with `doc.pdf.attachments`.
    pub attachments: Vec<PdfAttachmentData>,
    /// Optional target maximum PPI for deterministic Lanczos-3 downsampling of
    /// oversized raster images (`None` inherits `doc.print.max_ppi`).
    pub max_ppi: Option<f32>,
    /// Optional JPEG quality (`1..=100`) for re-encoding opaque color raster
    /// images as DCT JPEG when smaller than lossless PNG (and setting quality
    /// for downsampled JPEGs). `None` preserves original encoding.
    pub jpeg_quality: Option<u8>,
    /// Optional ISO-8601 UTC timestamp (`"YYYY-MM-DD"` or `"YYYY-MM-DDTHH:MM:SSZ"`).
    /// When omitted and PDF/A or embedded attachments require a creation date,
    /// a deterministic UTC timestamp is used.
    pub timestamp: Option<String>,
}

/// A font face the layout drew with.
#[derive(Clone, Debug, Serialize)]
pub struct UsedFont {
    pub family: String,
    pub weight: u16,
    pub italic: bool,
    pub stretch: f64,
    /// The file it was read from (and its index in a collection); none for
    /// a font given as bytes or bundled with Typst.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index: Option<u32>,
    pub pages: Vec<usize>,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Size {
    pub w: f64,
    pub h: f64,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Sides {
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub left: f64,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Margins {
    pub top: f64,
    pub bottom: f64,
    pub inside: f64,
    pub outside: f64,
}

fn ms<S: serde::Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_f64(d.as_secs_f64() * 1000.0)
}

/// Where a document's files are.
#[derive(Clone, Debug)]
pub struct Paths {
    /// Images, drawings and the document's font folders are under here.
    pub root: PathBuf,
    /// More font folders.
    pub font_dirs: Vec<PathBuf>,
    /// Also use the system's fonts.
    pub system_fonts: bool,
}

impl Paths {
    pub fn fonts_for(&self, doc: &Document) -> Fonts {
        let mut dirs: Vec<PathBuf> = doc.fonts.iter().map(|d| self.root.join(d)).collect();
        dirs.extend(self.font_dirs.iter().cloned());
        Fonts::new(&dirs, self.system_fonts)
    }
}

/// A document laid out by Typst, kept up to date as operations arrive.
/// The generated program, with where each node is in it.
#[derive(Debug, Serialize)]
pub struct SourceExport {
    pub text: String,
    pub prelude: usize,
    pub nodes: Vec<SourceNode>,
}

#[derive(Debug, Serialize)]
pub struct SourceNode {
    pub id: String,
    pub kind: &'static str,
    pub start: usize,
    pub end: usize,
}

pub struct Session {
    draft: Draft,
    paths: Paths,
    files: Files,
    fonts: Arc<Fonts>,
    virt: Virtual,
    program: Program,
    world: MtWorld,
    layout: Layout,
    patcher: Patcher,
    known: Known,
    warnings: Vec<String>,
    compile_time: Duration,
}

/// What has been worked out from the document and the layout in hand, each
/// when it is first asked for. A change replaces all of it.
#[derive(Default)]
struct Known {
    /// Each page's print and frame prints (a change hands on the next ones).
    prints: OnceLock<(Vec<u128>, Prints)>,
    /// The page each item of the content starts on (from 1), and its id.
    starts: OnceLock<Vec<(usize, String)>>,
    pages: OnceLock<Vec<PageInfo>>,
    ids: OnceLock<HashSet<String>>,
    generated: OnceLock<Generated>,
}

/// The Typst program generated for `doc`, without laying it out (for
/// debugging the generator when layout fails).
pub fn source_of(doc: &Document, paths: &Paths) -> String {
    let fonts = paths.fonts_for(doc);
    generate(doc, &fonts, &Virtual::default(), &Files::at(&paths.root)).full_source()
}

/// Times layout. WebAssembly in the browser has no clock to read, so there
/// it measures nothing.
struct Stopwatch(#[cfg(not(target_arch = "wasm32"))] std::time::Instant);

impl Stopwatch {
    fn start() -> Self {
        Self(
            #[cfg(not(target_arch = "wasm32"))]
            std::time::Instant::now(),
        )
    }

    fn elapsed(&self) -> Duration {
        #[cfg(not(target_arch = "wasm32"))]
        return self.0.elapsed();
        #[cfg(target_arch = "wasm32")]
        Duration::ZERO
    }
}

impl Session {
    pub fn new(doc: Document, paths: Paths) -> Result<Self, EngineError> {
        let fonts = Arc::new(paths.fonts_for(&doc));
        Self::with_fonts(doc, paths, fonts)
    }

    /// With a font set already scanned (scanning is the slow part of starting).
    pub fn with_fonts(doc: Document, paths: Paths, fonts: Arc<Fonts>) -> Result<Self, EngineError> {
        let files = Files::at(&paths.root);
        Self::with_files(doc, paths, fonts, files)
    }

    /// With the document's files given (in memory, or under a root).
    pub fn with_files(doc: Document, paths: Paths, fonts: Arc<Fonts>, files: Files) -> Result<Self, EngineError> {
        let virt = Virtual::default();
        let program = Program::new(&doc, &fonts, &virt, &files);
        let sources = program.sources().map(|(id, text)| (id, text.to_string()));
        let world = MtWorld::from_sources(program.main.clone(), sources, files.clone(), fonts.clone(), virt.clone());
        let start = Stopwatch::start();
        let mut compiled = compile(&world)?;
        let patcher = Patcher::new(&mut compiled);
        let warnings = said(&compiled);
        let layout = Layout::new(crate::effects::apply(compiled.document, &program.extras.effects));
        let compile_time = start.elapsed();
        virt.retain_keys(&program.extras.virt_keys);
        Ok(Self {
            draft: Draft::new(doc),
            paths,
            files,
            fonts,
            virt,
            program,
            world,
            layout,
            patcher,
            known: Known::default(),
            warnings,
            compile_time,
        })
    }

    pub fn document(&self) -> &Document {
        self.draft.document()
    }

    /// The document as JSON, written once and kept up to date.
    pub fn json(&self) -> &serde_json::Value {
        self.draft.json()
    }

    /// Every id the document gives a node.
    pub(crate) fn ids(&self) -> &HashSet<String> {
        self.known.ids.get_or_init(|| crate::editor::ids_of(self.document()))
    }

    pub fn layout(&self) -> &PagedDocument {
        self.layout.document()
    }

    /// The pages of [`Session::layout`], which take no more work.
    pub(crate) fn laid_out(&self) -> &[Page] {
        self.layout.pages()
    }

    pub fn world(&self) -> &MtWorld {
        &self.world
    }

    pub fn generated(&self) -> &Generated {
        self.known.generated.get_or_init(|| self.program.generated())
    }

    pub(crate) fn program(&self) -> &Program {
        &self.program
    }

    /// Where the program in hand, put together from parts of the programs
    /// before it, differs from one written from nothing, or the prints of its
    /// pages from ones just taken (for tests: nowhere).
    #[doc(hidden)]
    pub fn stale(&self) -> Option<String> {
        let kept = self.known.prints.get().map(|(pages, _)| pages);
        if kept.is_some_and(|pages| *pages != page_prints(self.layout.pages(), &Prints::new()).0) {
            return Some("the prints of the pages".into());
        }
        self.program.differs_from(&Program::new(self.document(), &self.fonts, &Virtual::default(), &self.files))
    }

    /// How many edits were put in place since the whole document was last
    /// laid out (for tests).
    #[doc(hidden)]
    pub fn patches(&self) -> usize {
        self.patcher.patches()
    }

    /// The generated program, for debugging the engine itself.
    pub fn source(&self) -> String {
        self.generated().full_source()
    }

    pub fn page_count(&self) -> usize {
        self.layout.pages().len()
    }

    pub fn compile_time(&self) -> Duration {
        self.compile_time
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    pub fn problems(&self) -> &[String] {
        &self.program.problems
    }

    pub fn fonts(&self) -> &Arc<Fonts> {
        &self.fonts
    }

    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    pub fn files(&self) -> &Files {
        &self.files
    }

    /// Applies `op`, regenerates the program and lays it out again
    /// incrementally. On failure the session is unchanged.
    pub fn apply(&mut self, op: &Op) -> Result<Change, EngineError> {
        let c = self.apply_all(std::slice::from_ref(op))?;
        Ok(Change { inverse: c.inverses.into_iter().next().expect("one operation"), changed_pages: c.changed_pages, page_count: c.page_count, compile: c.compile })
    }

    /// Applies operations in order and lays the result out once. On
    /// failure the session is unchanged.
    pub fn apply_all(&mut self, ops: &[Op]) -> Result<Changes, EngineError> {
        let (mut inverses, replaced) = self.draft.apply(ops).map_err(|e| EngineError(e.to_string()))?;
        inverses.reverse();
        let program = self.program.next(self.draft.document(), &self.fonts, &self.virt, &self.files, replaced.items().as_ref());
        let sources = self.world.snapshot();
        let followed = self.world.follow(&self.program, &program);
        let start = Stopwatch::start();
        if let Some(changed_pages) = self.patch(&program, &sources, &followed) {
            if !Arc::ptr_eq(&program.extras, &self.program.extras) {
                self.virt.retain_keys(&program.extras.virt_keys);
            }
            self.program = program;
            self.compile_time = start.elapsed();
            return Ok(Changes { inverses, changed_pages, page_count: self.layout.pages().len(), compile: self.compile_time });
        }
        if self.patcher.patches() > 0 {
            // What Typst remembers of blocks that were laid out alone goes
            // with this layout, not the next.
            forget(KEEP + 1);
        }
        match compile(&self.world) {
            Ok(mut compiled) => {
                let patcher = Patcher::new(&mut compiled);
                let warnings = said(&compiled);
                let layout = Layout::new(crate::effects::apply(compiled.document, &program.extras.effects));
                let compile = start.elapsed();
                let (prev_hashes, prev_prints) = self.known.prints.get_or_init(|| page_prints(self.layout.pages(), &Prints::new()));
                let (hashes, prints) = page_prints(layout.pages(), prev_prints);
                let changed_pages = (0..hashes.len()).filter(|&i| prev_hashes.get(i) != Some(&hashes[i])).map(|i| i + 1).collect();
                self.virt.retain_keys(&program.extras.virt_keys);
                self.program = program;
                self.layout = layout;
                self.patcher = patcher;
                self.known = Known { prints: OnceLock::from((hashes, prints)), ..Known::default() };
                self.warnings = warnings;
                self.compile_time = compile;
                Ok(Changes { inverses, changed_pages, page_count: self.layout.pages().len(), compile })
            }
            Err(e) => {
                self.world.restore(sources);
                self.virt.retain_keys(&self.program.extras.virt_keys);
                self.draft.restore(replaced);
                Err(e)
            }
        }
    }

    /// Brings the layout up to a program without laying all of it out, if
    /// that can be done. Gives the numbers of the pages it changes.
    fn patch(&mut self, program: &Program, was: &SourceSnapshot, followed: &Followed) -> Option<Vec<usize>> {
        if !self.world.read_same() {
            return None;
        }
        let changed = match followed {
            Followed::Same => Vec::new(),
            Followed::One(file) => {
                let effects = (&self.program.extras.effects, &program.extras.effects);
                let pages = self.patcher.patch(&self.world, was, *file, self.layout.pages(), effects.0, effects.1)?;
                let (mut hashes, known) = self.known.prints.take().unwrap_or_else(|| page_prints(self.layout.pages(), &Prints::new()));
                // The pages that were there stay until the frames of the new
                // ones are told apart from them by where they are.
                let _last: Vec<Page> = pages.into_iter().map(|(index, page)| self.layout.replace(index, page)).collect();
                let (next, prints) = page_prints(self.layout.pages(), &known);
                let changed = (0..next.len()).filter(|&i| hashes[i] != next[i]).map(|i| i + 1).collect();
                hashes = next;
                self.known.prints = OnceLock::from((hashes, prints));
                changed
            }
            Followed::Many => return None,
        };
        // Where the content's items start is as it was; what the document
        // says of them may not be.
        self.known = Known { prints: self.known.prints.take().map(OnceLock::from).unwrap_or_default(), starts: std::mem::take(&mut self.known.starts), ..Known::default() };
        Some(changed)
    }

    /// The node and plain-text offset under a point on a page (1-based
    /// page, points from the trim's top-left corner).
    pub fn locate(&self, page: usize, x_pt: f64, y_pt: f64) -> Option<(String, usize)> {
        let p = self.layout.pages().get(page.checked_sub(1)?)?;
        let mut best_text: Option<(f64, String, usize)> = None;
        let mut best_other: Option<(f64, String)> = None;
        locate_in_frame(
            &p.frame,
            Transform::identity(),
            x_pt,
            y_pt,
            self,
            &mut best_text,
            &mut best_other,
        );
        if let Some((_, id, offset)) = best_text {
            return Some((id, offset));
        }
        best_other.map(|(_, id)| (id, 0))
    }

    /// Where a node starts: 1-based page and point.
    pub fn position(&self, id: &str) -> Option<(usize, f64, f64)> {
        let label = Label::new(PicoStr::intern(id))?;
        let intro = self.layout().introspector();
        let loc = intro.query_label(label).ok()?.location()?;
        let pos = PagedIntrospector::position(intro, loc)?;
        Some((pos.page.get(), pos.point.x.to_pt(), pos.point.y.to_pt()))
    }

    /// The program the engine generated, and where each node is in it, in
    /// UTF-16 code units (as JavaScript counts); `prelude` is the length of
    /// Matenadar's own definitions at its start.
    pub fn source_export(&self) -> SourceExport {
        let (text, nodes) = self.generated().full_source_with_nodes();
        let mut wanted: Vec<usize> = nodes.iter().flat_map(|n| [n.src.start, n.src.end]).collect();
        wanted.push(crate::generate::PRELUDE.len().min(text.len()));
        wanted.sort_unstable();
        wanted.dedup();
        // One pass over the text turns byte offsets into UTF-16 ones.
        let mut utf16 = HashMap::with_capacity(wanted.len());
        let (mut byte, mut unit) = (0, 0);
        let mut chars = text.chars();
        for &w in &wanted {
            while byte < w {
                let Some(c) = chars.next() else { break };
                byte += c.len_utf8();
                unit += c.len_utf16();
            }
            utf16.insert(w, unit);
        }
        SourceExport {
            prelude: utf16[&crate::generate::PRELUDE.len().min(text.len())],
            nodes: nodes.iter().map(|n| SourceNode { id: n.id.clone(), kind: n.kind, start: utf16[&n.src.start], end: utf16[&n.src.end] }).collect(),
            text,
        }
    }

    /// Every page's geometry: trim, bleed, side, master and margins.
    pub fn pages(&self) -> Vec<PageInfo> {
        self.page_infos().to_vec()
    }

    /// What [`Session::pages`] says, worked out once for each layout.
    pub fn page_infos(&self) -> &[PageInfo] {
        self.known.pages.get_or_init(|| self.describe_pages())
    }

    /// Sections and pages mark their first page (`<mt-sec>`).
    fn find_starts(&self) -> Vec<(usize, String)> {
        let intro = self.layout().introspector();
        let mut starts: Vec<(usize, String)> = Vec::new();
        if let Some(label) = Label::new(PicoStr::intern("mt-sec")) {
            for m in intro.query(&typst::foundations::Selector::Label(label)).iter() {
                let page = m.location().and_then(|l| PagedIntrospector::page(intro, l)).map(|p| p.get());
                let id = match m.get_by_name("value").ok() {
                    Some(typst::foundations::Value::Dict(d)) => d.get("id").ok().and_then(|v| v.clone().cast::<typst::foundations::Str>().ok()).map(|s| s.to_string()),
                    _ => None,
                };
                if let (Some(p), Some(id)) = (page, id) {
                    starts.push((p, id));
                }
            }
        }
        starts.sort_by_key(|s| s.0);
        starts
    }

    fn describe_pages(&self) -> Vec<PageInfo> {
        let starts = self.known.starts.get_or_init(|| self.find_starts());
        let doc = self.document();
        let items_by_id: HashMap<&str, &matenadar_model::Item> = doc.content.iter().map(|c| (c.id(), c)).collect();
        let pt = |l: Option<matenadar_model::Length>, d: f64| l.and_then(|l| l.pt()).unwrap_or(d);
        // Each master's margins, on a recto and on a verso.
        let mut margins_of: HashMap<&str, Option<[Margins; 2]>> = HashMap::new();
        self.layout
            .pages()
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let page = i + 1;
                let recto = page % 2 == 1;
                let item = starts.partition_point(|s| s.0 <= page).checked_sub(1).map(|at| starts[at].1.clone());
                let item_ref = item.as_deref().and_then(|id| items_by_id.get(id).copied());
                let master = item_ref.and_then(|c| c.master());
                let notes = item_ref.and_then(|c| c.notes()).map(matenadar_model::Notes::plain_text);
                let margins = master.and_then(|m| {
                    *margins_of.entry(m).or_insert_with(|| {
                        let mg = doc.design.master(m)?.margins.unwrap_or_default();
                        Some([true, false].map(|recto| {
                            let (inside, outside) = match (mg.left, mg.right) {
                                (None, None) => (pt(mg.inside, 36.0), pt(mg.outside, 36.0)),
                                (l, r) if recto => (pt(l, 36.0), pt(r, 36.0)),
                                (l, r) => (pt(r, 36.0), pt(l, 36.0)),
                            };
                            Margins { top: pt(mg.top, 36.0), bottom: pt(mg.bottom, 36.0), inside, outside }
                        }))
                    })
                });
                PageInfo {
                    page,
                    label: p.number.to_string(),
                    side: if recto { "recto" } else { "verso" },
                    item,
                    master: master.map(str::to_string),
                    trim: Size { w: p.frame.width().to_pt(), h: p.frame.height().to_pt() },
                    bleed: Sides { top: p.bleed.top.to_pt(), right: p.bleed.right.to_pt(), bottom: p.bleed.bottom.to_pt(), left: p.bleed.left.to_pt() },
                    margins: margins.map(|[on_recto, on_verso]| if recto { on_recto } else { on_verso }),
                    notes,
                }
            })
            .collect()
    }

    /// Speaker notes for 1-based `page`, if the owning page, section, or spread has any.
    pub fn notes(&self, page: usize) -> Option<String> {
        self.page_infos().get(page.checked_sub(1)?)?.notes.clone()
    }

    /// The font faces the layout drew with, and where each came from: what
    /// another engine (the browser's) needs to lay the document out the same.
    pub fn fonts_used(&self) -> Vec<UsedFont> {
        /// Each font's pages, both in the order they are met.
        fn visit<'a>(frame: &'a typst::layout::Frame, page: usize, out: &mut Vec<(&'a typst::text::Font, Vec<usize>)>) {
            for (_, item) in frame.items() {
                match item {
                    typst::layout::FrameItem::Group(g) => visit(&g.frame, page, out),
                    typst::layout::FrameItem::Text(t) => {
                        let font = t.font.font();
                        match out.iter_mut().find(|(f, _)| *f == font) {
                            Some((_, pages)) if pages.last() == Some(&page) => {}
                            Some((_, pages)) => pages.push(page),
                            None => out.push((font, vec![page])),
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut seen = Vec::new();
        for (i, p) in self.layout.pages().iter().enumerate() {
            visit(&p.frame, i + 1, &mut seen);
        }
        seen.into_iter()
            .map(|(font, pages)| {
                let info = font.info();
                let file = self.fonts.file_of(font);
                UsedFont {
                    family: info.family.clone(),
                    weight: info.variant.weight.to_number(),
                    italic: info.variant.style != typst::text::FontStyle::Normal,
                    stretch: info.variant.stretch.to_ratio().get() * 100.0,
                    file: file.as_ref().map(|f| f.0.display().to_string()),
                    index: file.map(|f| f.1),
                    pages,
                }
            })
            .collect()
    }

    /// One hash per page, equal wherever the engine runs when the pages are
    /// the same (the browser's build and the command line's).
    pub fn fingerprints(&self) -> Vec<String> {
        let print = |p: &typst_layout::Page| {
            format!(
                "{:032x}",
                print_of(&p.frame, &self.program.extras.lazy_images, &self.program.extras.lazy_shadows, &self.program.extras.effects, &self.files)
            )
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            use rayon::prelude::*;
            self.layout.pages().par_iter().map(print).collect()
        }
        #[cfg(target_arch = "wasm32")]
        self.layout.pages().iter().map(print).collect()
    }

    pub fn pdf(&self) -> Result<Vec<u8>, EngineError> {
        self.pdf_with_options(&PdfOptions::default())
    }

    /// Exports the document as PDF with explicit standards, tagging,
    /// programmatic embedded attachments, and optional deterministic image
    /// downsampling (`max_ppi`).
    pub fn pdf_with_options(&self, opts: &PdfOptions) -> Result<Vec<u8>, EngineError> {
        let std_names: Vec<String> = if !opts.standards.is_empty() {
            opts.standards.clone()
        } else {
            self.document().pdf.as_ref().map(|p| p.resolved_standards()).unwrap_or_default()
        };
        let standards = parse_pdf_standards(&std_names)?;
        let tagged = opts
            .tagged
            .or_else(|| self.document().pdf.as_ref().and_then(|p| p.tagged))
            .unwrap_or(true);
        let max_ppi = opts
            .max_ppi
            .or_else(|| self.document().print.as_ref().and_then(|p| p.max_ppi).map(|v| v as f32));

        let mut export_layout = if opts.attachments.is_empty() {
            None
        } else {
            let virt = self.virt.snapshot();
            let mut extra = String::new();
            for (i, att) in opts.attachments.iter().enumerate() {
                if att.name.trim().is_empty() {
                    return Err(EngineError("PDF attachment name cannot be empty".into()));
                }
                let vpath = virt.insert(&format!("pdf-att-{i}.bin"), att.data.clone());
                extra.push_str(&crate::generate::pdf_attach_stmt(
                    &att.name,
                    &vpath,
                    att.mime.as_deref(),
                    att.description.as_deref(),
                    att.relationship.as_deref(),
                ));
            }
            let world = self.world.with_main(&format!("{}\n{extra}", self.program.main), virt);
            let layout = compile(&world)?.document;
            Some(crate::effects::apply(layout, &self.program.extras.effects))
        };

        // Materialize lazy raster images and soft shadows (applying filter, mask,
        // opacity, max_ppi, and jpeg_quality in one parallel pass on native).
        if !self.program.extras.lazy_images.is_empty() || !self.program.extras.lazy_shadows.is_empty() {
            let base = export_layout.take().unwrap_or_else(|| self.layout().clone());
            export_layout = Some(crate::lazy_images::materialize_document_for_pdf(
                base,
                &self.program.extras.lazy_images,
                &self.program.extras.lazy_shadows,
                &self.files,
                max_ppi,
                opts.jpeg_quality,
            ));
        }

        // Also handle any non-lazy raster images if max_ppi or jpeg_quality was requested.
        if (max_ppi.is_some() || opts.jpeg_quality.is_some()) && self.program.extras.lazy_images.is_empty() {
            let base = export_layout.take().unwrap_or_else(|| self.layout().clone());
            export_layout = Some(crate::resample::downsample_document_with_options(base, max_ppi, opts.jpeg_quality));
        }

        // Prepare blend modes, isolated group opacity, and backdrop blur for PDF export
        // (zero-cost passthrough when no page uses compositing effects).
        if !self.program.extras.effects.is_empty() {
            let base = export_layout.take().unwrap_or_else(|| self.layout().clone());
            export_layout = Some(crate::composite::prepare_document_for_pdf(base, &self.program.extras.effects, max_ppi));
        }

        let has_attachments = !opts.attachments.is_empty()
            || self.document().pdf.as_ref().is_some_and(|p| !p.attachments.is_empty());
        let needs_date = has_attachments || std_names.iter().any(|s| s.trim().to_ascii_lowercase().starts_with("a-"));
        let timestamp = match opts.timestamp.as_deref() {
            Some(ts) => Some(parse_pdf_timestamp(ts)?),
            None if needs_date => Some(typst_pdf::Timestamp::new_utc(
                typst::foundations::Datetime::from_ymd_hms(2026, 1, 1, 0, 0, 0).expect("valid fallback date"),
            )),
            None => None,
        };

        let target = export_layout.as_ref().unwrap_or_else(|| self.layout());
        let typst_opts = typst_pdf::PdfOptions {
            ident: typst::foundations::Smart::Custom(self.document().meta.title.clone()),
            timestamp,
            standards,
            tagged,
            ..Default::default()
        };
        typst_pdf::pdf(target, &typst_opts).map_err(diagnostics)
    }

    pub fn svg(&self, page: usize, bleed: bool) -> Option<String> {
        let page = self.layout.pages().get(page.checked_sub(1)?)?;
        let extras = &self.program.extras;
        let opts = typst_svg::SvgOptions { render_bleed: bleed, ..Default::default() };
        let svg = crate::composite::svg_page(page, &opts, &extras.effects);
        Some(crate::embed::fill(svg, &page.frame, &mut |key| {
            crate::lazy_images::file_of(key, &extras.lazy_images, &extras.lazy_shadows, &self.files)
        }))
    }

    /// A page as PNG at `dpi` dots per inch. Below 200 dpi the page is drawn
    /// at twice the size and scaled down, for smooth edges: small type, hairlines
    /// and QR codes stay legible on screen.
    pub fn png(&self, page: usize, dpi: f32, bleed: bool) -> Option<Vec<u8>> {
        let factor = if dpi < 200.0 { 2.0 } else { 1.0 };
        let pixmap = self.draw(page, dpi * factor / 72.0, bleed, None)?;
        if factor == 1.0 { crate::png::encode(&pixmap) } else { crate::png::encode_half(&pixmap) }
    }

    /// A page as `png` draws it, without its bleed: a PNG, or a JPEG of `quality` where a PNG
    /// as `tiny_skia` writes it takes more than `limit` bytes. With the file's extension.
    pub fn png_or_jpeg(&self, page: usize, dpi: f32, limit: usize, quality: u8) -> Option<(Vec<u8>, &'static str)> {
        let factor = if dpi < 200.0 { 2.0 } else { 1.0 };
        let pixmap = self.draw(page, dpi * factor / 72.0, false, None)?;
        let half = factor == 2.0;
        let png = if half { crate::png::encode_half(&pixmap) } else { crate::png::encode(&pixmap) }?;
        // Ours comes out a little larger or smaller; far from the limit that can't matter.
        let large = if (limit / 4..limit * 4).contains(&png.len()) {
            let theirs = if half { crate::png::halve(&pixmap)?.encode_png() } else { pixmap.encode_png() };
            theirs.ok()?.len() > limit
        } else {
            png.len() > limit
        };
        if large && let Some((_, _, jpeg)) = crate::jpeg::encode_page(&pixmap, half, quality.clamp(1, 100)) {
            return Some((jpeg, "jpg"));
        }
        Some((png, "png"))
    }

    /// A page drawn at `scale` pixels per point, without the text runs `drop` picks, when given.
    fn draw(&self, page: usize, scale: f32, bleed: bool, drop: Option<&dyn Fn(&TextItem) -> bool>) -> Option<tiny_skia::Pixmap> {
        let opts = typst_render::RenderOptions { pixel_per_pt: typst::utils::Scalar::new(scale.into()), render_bleed: bleed };
        let extras = &self.program.extras;
        let mut page = self.layout.pages().get(page.checked_sub(1)?)?;
        let textless;
        if let Some(drop) = drop {
            textless = typst_layout::Page { frame: without_text(&page.frame, drop), ..page.clone() };
            page = &textless;
        }
        Some(crate::composite::render_page_with(page, &opts, &extras.effects, &|page, opts| {
            let page = crate::lazy_images::materialize_page_for(page, &extras.lazy_images, &extras.lazy_shadows, &self.files, opts);
            typst_render::render(&page, opts)
        }))
    }
}

impl Session {
    /// A page as straight (not premultiplied) RGBA pixels, `scale` pixels
    /// per point, for a canvas: (width, height, pixels).
    pub fn rgba(&self, page: usize, scale: f32, bleed: bool) -> Option<(u32, u32, Vec<u8>)> {
        let pixmap = self.draw(page, scale, bleed, None)?;
        let (w, h) = (pixmap.width(), pixmap.height());
        let mut data = pixmap.take();
        for px in data.as_chunks_mut::<4>().0 {
            let a = px[3] as u32;
            if a != 0 && a != 255 {
                for c in &mut px[..3] {
                    *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        Some((w, h, data))
    }

    /// A page as RGB pixels on white paper at `dpi`, drawn once (no
    /// supersampling), for pictures that are compressed next (an ebook's
    /// pages); without the text runs `drop` picks, when given.
    pub fn rgb(&self, page: usize, dpi: f32, drop: Option<&dyn Fn(&TextItem) -> bool>) -> Option<(u32, u32, Vec<u8>)> {
        let pixmap = self.draw(page, dpi / 72.0, false, drop)?;
        let (w, h) = (pixmap.width(), pixmap.height());
        let mut rgb = vec![0; w as usize * h as usize * 3];
        for (px, out) in pixmap.data().as_chunks::<4>().0.iter().zip(rgb.as_chunks_mut::<3>().0) {
            // Premultiplied: over white, each channel gains what the alpha leaves.
            let paper = 255 - px[3];
            *out = [px[0].saturating_add(paper), px[1].saturating_add(paper), px[2].saturating_add(paper)];
        }
        Some((w, h, rgb))
    }

    /// What `rgb` gives, as JPEG bytes of `quality`: `(width, height, jpeg)`.
    pub fn jpeg_without(&self, page: usize, dpi: f32, quality: u8, drop: &dyn Fn(&TextItem) -> bool) -> Option<(u32, u32, Vec<u8>)> {
        crate::jpeg::encode_page(&self.draw(page, dpi / 72.0, false, Some(drop))?, false, quality.clamp(1, 100))
    }

    /// A page rendered over white paper directly as JPEG bytes `(width, height, jpeg)`.
    /// Uses 2× supersampling below 200 dpi when `supersample` is true.
    pub fn jpeg(&self, page: usize, dpi: f32, bleed: bool, quality: u8, supersample: bool) -> Option<(u32, u32, Vec<u8>)> {
        let factor = if supersample && dpi < 200.0 { 2.0 } else { 1.0 };
        let pixmap = self.draw(page, dpi * factor / 72.0, bleed, None)?;
        crate::jpeg::encode_page(&pixmap, factor == 2.0, quality.clamp(1, 100))
    }

    /// Fraction of pixels on `page` darker than 245/255 when rendered over white paper.
    pub fn ink_fraction(&self, page: usize, dpi: f32, bleed: bool) -> Option<f64> {
        let pixmap = self.draw(page, dpi / 72.0, bleed, None)?;
        let count = (pixmap.width() as usize) * (pixmap.height() as usize);
        if count == 0 {
            return Some(0.0);
        }
        let mut ink: usize = 0;
        for px in pixmap.data().as_chunks::<4>().0 {
            // Bare paper, which most of a page is.
            if *px == [255; 4] {
                continue;
            }
            // Premultiplied over white: straight_c * a + 255 * (1 - a) == px[c] + (255 - px[3]).
            let paper = 255.0 - px[3] as f64;
            let r = (px[0] as f64 + paper).min(255.0);
            let g = (px[1] as f64 + paper).min(255.0);
            let b = (px[2] as f64 + paper).min(255.0);
            let gray = 0.299 * r + 0.587 * g + 0.114 * b;
            if gray < 245.0 {
                ink += 1;
            }
        }
        Some(ink as f64 / count as f64)
    }

    /// 1-based numbers of effectively blank pages (`ink_fraction < threshold` at `dpi`).
    /// Pages with substantial text or images are skipped without rasterizing;
    /// the others are rasterized, in parallel on native targets.
    pub fn blank_pages(&self, dpi: f32, threshold: f64) -> Vec<usize> {
        let blank = |&page: &usize| {
            !crate::inspect::has_content(self, page) && self.ink_fraction(page, dpi, true).is_some_and(|f| f < threshold)
        };
        let pages = 1..=self.page_count();
        #[cfg(not(target_arch = "wasm32"))]
        {
            use rayon::prelude::*;
            pages.into_par_iter().filter(blank).collect()
        }
        #[cfg(target_arch = "wasm32")]
        pages.filter(blank).collect()
    }
}

/// A frame with the text runs `drop` picks left out, groups and all else kept.
fn without_text(frame: &Frame, drop: &dyn Fn(&TextItem) -> bool) -> Frame {
    let mut out = Frame::new(frame.size(), frame.kind());
    for (pos, item) in frame.items() {
        match item {
            FrameItem::Text(t) if drop(t) => {}
            FrameItem::Group(g) => {
                let mut g = g.clone();
                g.frame = without_text(&g.frame, drop);
                out.push(*pos, FrameItem::Group(g));
            }
            other => out.push(*pos, other.clone()),
        }
    }
    out
}

/// Clears Typst's global memoization cache and Matenadar's static image/check
/// caches immediately (useful before opening a new document in 32-bit WebAssembly).
pub fn evict_cache() {
    comemo::evict(0);
    crate::lazy_images::clear_caches();
    crate::resample::clear_cache();
    crate::generate::clear_caches();
    crate::check::clear_cache();
    crate::svg::clear_caches();
}

/// How many layouts what Typst remembers may go unused for before it is
/// forgotten. On 32-bit WebAssembly only the latest is kept warm, so
/// back-to-back opens or wide edits never double peak linear memory.
const KEEP: usize = if cfg!(target_arch = "wasm32") { 1 } else { 10 };

fn compile(world: &MtWorld) -> Result<Compiled, EngineError> {
    let last = world.note_read(FilesRead::new());
    let compiled = crate::compile::compile(world);
    if compiled.is_err() {
        // The layout in hand stays, and with it what it was made from.
        world.note_read(last);
    }
    // Typst memoizes the layout and keeps every result until told to forget:
    // without this, each edit's layouts stay for good (half a megabyte a
    // keystroke on a short book, and WebAssembly memory never shrinks).
    forget(KEEP);
    compiled.map_err(diagnostics)
}

/// Forgets what went unused in the last `max_age` layouts: what Typst made, and pictures scaled for it.
fn forget(max_age: usize) {
    comemo::evict(max_age);
    crate::lazy_images::evict(max_age);
}

/// What Typst warned of.
fn said(compiled: &Compiled) -> Vec<String> {
    compiled.warnings.iter().map(|w| w.message.to_string()).collect()
}

fn parse_pdf_standards(names: &[String]) -> Result<typst_pdf::PdfStandards, EngineError> {
    use typst_pdf::PdfStandard;
    if names.is_empty() {
        return Ok(typst_pdf::PdfStandards::default());
    }
    let mut list = Vec::with_capacity(names.len());
    for raw in names {
        let s = match raw.trim().to_ascii_lowercase().as_str() {
            "1.4" => PdfStandard::V_1_4,
            "1.5" => PdfStandard::V_1_5,
            "1.6" => PdfStandard::V_1_6,
            "1.7" => PdfStandard::V_1_7,
            "2.0" => PdfStandard::V_2_0,
            "a-1b" | "pdf/a-1b" => PdfStandard::A_1b,
            "a-1a" | "pdf/a-1a" => PdfStandard::A_1a,
            "a-2b" | "pdf/a-2b" => PdfStandard::A_2b,
            "a-2u" | "pdf/a-2u" => PdfStandard::A_2u,
            "a-2a" | "pdf/a-2a" => PdfStandard::A_2a,
            "a-3b" | "pdf/a-3b" => PdfStandard::A_3b,
            "a-3u" | "pdf/a-3u" => PdfStandard::A_3u,
            "a-3a" | "pdf/a-3a" => PdfStandard::A_3a,
            "a-4" | "pdf/a-4" => PdfStandard::A_4,
            "a-4f" | "pdf/a-4f" => PdfStandard::A_4f,
            "a-4e" | "pdf/a-4e" => PdfStandard::A_4e,
            "ua-1" | "pdf/ua-1" => PdfStandard::Ua_1,
            other => {
                return Err(EngineError(format!(
                    "unknown PDF standard \"{other}\" (use {})",
                    matenadar_model::PDF_STANDARDS.join(", ")
                )));
            }
        };
        list.push(s);
    }
    typst_pdf::PdfStandards::new(&list).map_err(|e| EngineError(e.message().to_string()))
}

fn parse_pdf_timestamp(raw: &str) -> Result<typst_pdf::Timestamp, EngineError> {
    let s = raw.trim().trim_end_matches('Z');
    let (date_part, time_part) = match s.split_once('T') {
        Some((d, t)) => (d, Some(t)),
        None => (s, None),
    };
    let d: Vec<&str> = date_part.split('-').collect();
    if d.len() != 3 {
        return Err(EngineError(format!("invalid PDF timestamp \"{raw}\" (use YYYY-MM-DD or YYYY-MM-DDTHH:MM:SSZ)")));
    }
    let y: i32 = d[0].parse().map_err(|_| EngineError(format!("invalid year in timestamp \"{raw}\"")))?;
    let m: u8 = d[1].parse().map_err(|_| EngineError(format!("invalid month in timestamp \"{raw}\"")))?;
    let day: u8 = d[2].parse().map_err(|_| EngineError(format!("invalid day in timestamp \"{raw}\"")))?;
    let (hh, mm, ss) = if let Some(tp) = time_part {
        let t: Vec<&str> = tp.split(':').collect();
        if t.len() < 2 || t.len() > 3 {
            return Err(EngineError(format!("invalid time in timestamp \"{raw}\"")));
        }
        let h: u8 = t[0].parse().map_err(|_| EngineError(format!("invalid hour in timestamp \"{raw}\"")))?;
        let min: u8 = t[1].parse().map_err(|_| EngineError(format!("invalid minute in timestamp \"{raw}\"")))?;
        let sec: u8 = if t.len() == 3 {
            t[2].split('.').next().unwrap_or("0").parse().map_err(|_| EngineError(format!("invalid second in timestamp \"{raw}\"")))?
        } else {
            0
        };
        (h, min, sec)
    } else {
        (0, 0, 0)
    };
    let dt = typst::foundations::Datetime::from_ymd_hms(y, m, day, hh, mm, ss)
        .ok_or_else(|| EngineError(format!("out-of-range PDF timestamp \"{raw}\"")))?;
    Ok(typst_pdf::Timestamp::new_utc(dt))
}

fn diagnostics(errors: typst::ecow::EcoVec<typst::diag::SourceDiagnostic>) -> EngineError {
    EngineError(
        errors
            .iter()
            .map(|d| {
                let mut m = d.message.to_string();
                for h in &d.hints {
                    m.push_str(&format!(" (hint: {})", h.v));
                }
                m
            })
            .collect::<Vec<_>>()
            .join("; "),
    )
}

/// Zero-allocation wrapper for hashing glyph geometry without building a temp `Vec`.
struct GlyphRunHash<'a>(&'a [typst::text::Glyph]);

impl Hash for GlyphRunHash<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.len().hash(state);
        for g in self.0 {
            (g.id, g.x_advance, g.x_offset, g.y_advance, g.y_offset).hash(state);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn locate_in_frame(
    frame: &Frame,
    ts: Transform,
    x_pt: f64,
    y_pt: f64,
    s: &Session,
    best_text: &mut Option<(f64, String, usize)>,
    best_other: &mut Option<(f64, String)>,
) {
    let box_of = |at: Point, sz: TypstSize, ts: Transform| -> (f64, f64, f64, f64) {
        let pts = [
            at.transform(ts),
            Point::new(at.x + sz.x, at.y).transform(ts),
            Point::new(at.x, at.y + sz.y).transform(ts),
            Point::new(at.x + sz.x, at.y + sz.y).transform(ts),
        ];
        let x0 = pts.iter().map(|p| p.x.to_pt()).fold(f64::INFINITY, f64::min);
        let x1 = pts.iter().map(|p| p.x.to_pt()).fold(f64::NEG_INFINITY, f64::max);
        let y0 = pts.iter().map(|p| p.y.to_pt()).fold(f64::INFINITY, f64::min);
        let y1 = pts.iter().map(|p| p.y.to_pt()).fold(f64::NEG_INFINITY, f64::max);
        (x0, y0, x1, y1)
    };
    for (pos, item) in frame.items() {
        match item {
            FrameItem::Group(g) => {
                let ts2 = ts.pre_concat(Transform::translate(pos.x, pos.y)).pre_concat(g.transform);
                locate_in_frame(&g.frame, ts2, x_pt, y_pt, s, best_text, best_other);
            }
            FrameItem::Text(text) => {
                let metrics = text.font.metrics();
                let asc = metrics.ascender.at(text.size);
                let desc = metrics.descender.at(text.size);
                let h = asc - desc;
                let width: Abs = text.glyphs.iter().map(|g| g.x_advance.at(text.size)).sum();
                let (x0, y0, x1, y1) = box_of(Point::new(pos.x, pos.y - asc), TypstSize::new(width, h), ts);
                let slop = 2.0;
                if x_pt < x0 - slop || x_pt > x1 + slop || y_pt < y0 - slop || y_pt > y1 + slop {
                    continue;
                }
                let mut gx = Abs::zero();
                for glyph in &text.glyphs {
                    let adv = glyph.x_advance.at(text.size);
                    let (gx0, gy0, gx1, gy1) = box_of(Point::new(pos.x + gx, pos.y - asc), TypstSize::new(adv, h), ts);
                    gx += adv;
                    let dx = if x_pt < gx0 { gx0 - x_pt } else if x_pt > gx1 { x_pt - gx1 } else { 0.0 };
                    let dy = if y_pt < gy0 { gy0 - y_pt } else if y_pt > gy1 { y_pt - gy1 } else { 0.0 };
                    let dist = dx * dx + dy * dy;
                    if let Some(loc) = s.world.locate_span(glyph.span.0)
                        && let Some(map) = s.program.map_for(loc.file)
                    {
                        let right_half = x_pt > (gx0 + gx1) * 0.5;
                        let range_len = glyph.range().len();
                        let src = if loc.is_text {
                            loc.offset + glyph.span.1 as usize + if right_half { range_len } else { 0 }
                        } else {
                            loc.offset + if right_half { loc.len } else { 0 }
                        };
                        if let Some((node, off)) = map.locate(src) {
                            if best_text.as_ref().is_none_or(|b| dist < b.0) {
                                *best_text = Some((dist, node.to_string(), off));
                            }
                        } else if let Some(n) = map.node_at(loc.offset) {
                            let area = (x1 - x0).max(0.0) * (y1 - y0).max(0.0);
                            if best_other.as_ref().is_none_or(|b| area < b.0) {
                                *best_other = Some((area, n.id.clone()));
                            }
                        }
                    }
                }
            }
            FrameItem::Image(_, size, span) => {
                let (x0, y0, x1, y1) = box_of(*pos, *size, ts);
                if x_pt >= x0 - 1.0 && x_pt <= x1 + 1.0 && y_pt >= y0 - 1.0 && y_pt <= y1 + 1.0
                    && let Some(loc) = s.world.locate_span(*span)
                    && let Some(map) = s.program.map_for(loc.file)
                    && let Some(n) = map.node_at(loc.offset)
                {
                    let area = (x1 - x0).max(0.0) * (y1 - y0).max(0.0);
                    if best_other.as_ref().is_none_or(|b| area < b.0) {
                        *best_other = Some((area, n.id.clone()));
                    }
                }
            }
            FrameItem::Shape(shape, span) => {
                let b = crate::inspect::fast_shape_bbox(shape);
                let (x0, y0, x1, y1) = box_of(*pos + b.min, TypstSize::new(b.max.x - b.min.x, b.max.y - b.min.y), ts);
                if x_pt >= x0 - 1.0 && x_pt <= x1 + 1.0 && y_pt >= y0 - 1.0 && y_pt <= y1 + 1.0
                    && let Some(loc) = s.world.locate_span(*span)
                    && let Some(map) = s.program.map_for(loc.file)
                    && let Some(n) = map.node_at(loc.offset)
                {
                    let area = (x1 - x0).max(0.0) * (y1 - y0).max(0.0);
                    if best_other.as_ref().is_none_or(|b| area < b.0) {
                        *best_other = Some((area, n.id.clone()));
                    }
                }
            }
            _ => {}
        }
    }
}

/// Prints of frames (what they draw, as in `frame_print`), by where a
/// frame's items are in memory and its size. Those of the layout in hand: that
/// layout keeps their items alive, so a frame of the next layout whose items
/// are at the same place is the very same frame, kept by Typst's memory of
/// layouts, and its print is known without looking at it again.
type Prints = HashMap<(usize, usize, u64, u64), u128>;

/// Each page's print, for telling which pages a change touched, and the
/// prints of every frame met (for the next change). After an edit, only the
/// frames laid out anew are looked at: a long book costs what the edit does.
fn page_prints(pages: &[Page], known: &Prints) -> (Vec<u128>, Prints) {
    let mut next = Prints::with_capacity(known.len());
    let pages = pages.iter().map(|p| frame_print(&p.frame, known, &mut next)).collect();
    (pages, next)
}

/// What a frame draws, leaving out where in the generated program each
/// piece came from (those positions move when text before them changes).
fn frame_print(frame: &typst::layout::Frame, known: &Prints, next: &mut Prints) -> u128 {
    use typst::layout::FrameItem;
    use typst::utils::hash128;
    let items = frame.items().as_slice();
    let size = frame.size();
    let key = (items.as_ptr() as usize, items.len(), size.x.to_raw().to_bits(), size.y.to_raw().to_bits());
    if let Some(&h) = known.get(&key).or_else(|| next.get(&key)) {
        next.insert(key, h);
        return h;
    }
    let mut parts = Vec::with_capacity(items.len() + 1);
    parts.push(hash128(&size));
    for (pos, item) in items {
        match item {
            FrameItem::Group(g) => parts.push(hash128(&(pos, g.transform, &g.clip, g.label, frame_print(&g.frame, known, next)))),
            FrameItem::Text(t) => {
                parts.push(hash128(&(pos, &t.font, t.size, &t.fill, &t.stroke, t.lang, t.region, &t.text, GlyphRunHash(&t.glyphs))));
            }
            FrameItem::Shape(shape, _) => parts.push(hash128(&(pos, shape))),
            FrameItem::Image(image, size, _) => parts.push(hash128(&(pos, image, size))),
            FrameItem::Link(_, size) => parts.push(hash128(&(pos, size))),
            FrameItem::Tag(_) => {}
        }
    }
    let h = hash128(&parts);
    next.insert(key, h);
    h
}

/// A hash of what a frame draws, leaving out where in the generated
/// program each piece came from: those positions differ between a document
/// edited in place and the same document laid out afresh.
/// Lazy raster placeholders, soft shadows, and compositing effects are hashed
/// deterministically so CLI (disk mtime) and WASM (in-memory) match exactly.
fn print_of(
    frame: &typst::layout::Frame,
    lazy_images: &HashMap<u128, crate::lazy_images::LazyImageSpec>,
    lazy_shadows: &HashMap<u128, crate::blur::ShadowSpec>,
    effects: &HashMap<u64, crate::effects::Effect>,
    files: &Files,
) -> u128 {
    fn visit(
        frame: &typst::layout::Frame,
        lazy_images: &HashMap<u128, crate::lazy_images::LazyImageSpec>,
        lazy_shadows: &HashMap<u128, crate::blur::ShadowSpec>,
        effects: &HashMap<u64, crate::effects::Effect>,
        files: &Files,
        out: &mut Vec<u128>,
    ) {
        use typst::layout::FrameItem;
        use typst::utils::hash128;
        out.push(hash128(&frame.size()));
        for (pos, item) in frame.items() {
            match item {
                FrameItem::Group(g) => {
                    out.push(hash128(&(pos, g.transform, &g.clip)));
                    if let Some(eff) = crate::effects::key_of(g.label).and_then(|k| effects.get(&k)).filter(|e| e.needs_compositing()) {
                        out.push(hash128(&(
                            "comp",
                            eff.opacity.to_bits(),
                            eff.blend.map(|b| b.as_str()),
                            eff.isolate,
                            eff.backdrop_blur_pt.map(f64::to_bits),
                            eff.backdrop_clip.as_ref().map(|c| format!("{c:?}")),
                        )));
                    }
                    visit(&g.frame, lazy_images, lazy_shadows, effects, files, out);
                    out.push(0);
                }
                FrameItem::Text(t) => {
                    out.push(hash128(&(pos, &t.font, t.size, &t.fill, &t.stroke, t.lang, t.region, &t.text, GlyphRunHash(&t.glyphs))));
                }
                FrameItem::Shape(shape, _) => out.push(hash128(&(pos, shape))),
                FrameItem::Image(image, size, _) => {
                    if let Some(spec) = crate::lazy_images::lookup(image, lazy_images) {
                        let content_hash = files
                            .read(&spec.path)
                            .map(|b| hash128(b.as_slice()))
                            .unwrap_or(spec.version);
                        let filter_json = spec.filter.as_ref().and_then(|f| serde_json::to_string(f).ok()).unwrap_or_default();
                        let mask_hash = spec.mask.as_ref().map(|m| {
                            let ext_hash = m.mask_src.as_deref().and_then(|ms| files.read(ms)).map(|b| hash128(b.as_slice()));
                            hash128(&(
                                m.feather_x.to_bits(),
                                m.feather_y.to_bits(),
                                m.shape_ellipse,
                                format!("{:?}", m.gradient),
                                &m.mask_src,
                                ext_hash,
                                m.mask_alpha_mode,
                                m.invert,
                            ))
                        });
                        out.push(hash128(&(
                            "lazy",
                            pos,
                            size,
                            &spec.path,
                            spec.width,
                            spec.height,
                            spec.dpi.map(f64::to_bits),
                            filter_json,
                            spec.opacity.to_bits(),
                            content_hash,
                            mask_hash,
                        )));
                    } else if let Some(sh) = crate::lazy_images::lookup_shadow(image, lazy_shadows) {
                        out.push(hash128(&("lazy-shadow", pos, size, format!("{sh:?}"))));
                    } else {
                        out.push(hash128(&(pos, image, size)));
                    }
                }
                FrameItem::Link(_, size) => out.push(hash128(&(pos, size))),
                FrameItem::Tag(_) => {}
            }
        }
    }
    let mut parts = Vec::new();
    visit(frame, lazy_images, lazy_shadows, effects, files, &mut parts);
    typst::utils::hash128(&parts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Pictures and shadows of every kind, on a plain page and in the layers of another.
    fn pictures() -> Session {
        let photo = image::RgbImage::from_fn(330, 220, |x, y| image::Rgb([(x * 5) as u8, (y * 3) as u8, (x * y / 7) as u8]));
        let logo = image::RgbaImage::from_fn(64, 48, |x, y| image::Rgba([(x * 4) as u8, (y * 5) as u8, 90, if (x + y) % 9 < 5 { 255 } else { 40 }]));
        let file = |img: image::DynamicImage, format| {
            let mut out = std::io::Cursor::new(Vec::new());
            img.write_to(&mut out, format).unwrap();
            out.into_inner()
        };
        let files = Files::memory();
        files.give("photo.jpg", file(photo.clone().into(), image::ImageFormat::Jpeg));
        files.give("photo.png", file(photo.into(), image::ImageFormat::Png));
        files.give("logo.webp", file(logo.into(), image::ImageFormat::WebP));
        let doc = Document::from_value(json!({
            "matenadar": "1",
            "meta": {"title": "Pictures"},
            "design": {"masters": {"m": {"width": 400, "height": 500, "bleed": 9}}},
            "content": [{"type": "page", "id": "p", "master": "m", "elements": [
                {"type": "image", "src": "photo.jpg", "x": -9, "y": -9, "w": 209, "h": 150, "fit": "cover"},
                {"type": "image", "src": "photo.jpg", "x": 210, "y": 20, "w": 100, "h": 150, "rotate": 90},
                {"type": "image", "src": "photo.jpg", "x": 210, "y": 150, "w": 120, "h": 80, "rotate": 25, "filter": {"gray": true, "contrast": 3}},
                {"type": "image", "src": "photo.png", "x": 20, "y": 180, "w": 100, "h": 70, "filter": {"gamma": 1.3}, "opacity": 0.7},
                {"type": "image", "src": "photo.png", "x": 20, "y": 270, "w": 140, "h": 95, "mask": {"feather": 20}},
                {"type": "image", "src": "logo.webp", "x": 200, "y": 270, "w": 180, "h": 135, "rotate": -90},
                {"type": "rect", "x": 60, "y": 400, "w": 200, "h": 60, "fill": "#ffffff", "shadow": {"dx": 3, "dy": 8, "blur": 14, "color": "#1e3a8a66"}}
            ]}, {"type": "page", "id": "layers", "master": "m", "elements": [
                {"type": "image", "src": "photo.jpg", "x": -9, "y": -9, "w": 418, "h": 300, "fit": "cover"},
                {"type": "group", "x": 30, "y": 40, "w": 200, "h": 150, "blend": "multiply", "opacity": 0.8, "rotate": 12, "children": [
                    {"type": "image", "src": "photo.png", "x": 0, "y": 0, "w": 120, "h": 90},
                    {"type": "image", "src": "photo.jpg", "x": 60, "y": 40, "w": 90, "h": 60, "rotate": 30, "blend": "screen"}
                ]},
                {"type": "group", "x": 210, "y": 90, "w": 160, "h": 120, "radius": 12, "backdrop_blur": 9, "fill": "#ffffff55", "shadow": {"dx": 0, "dy": 6, "blur": 12, "color": "#0008"}, "children": [
                    {"type": "image", "src": "logo.webp", "x": 20, "y": 10, "w": 100, "h": 75}
                ]},
                {"type": "group", "x": 40, "y": 260, "w": 250, "h": 200, "isolate": true, "opacity": 0.6, "children": [
                    {"type": "image", "src": "photo.png", "x": 0, "y": 0, "w": 140, "h": 95, "mask": {"feather": 20}},
                    {"type": "image", "src": "photo.jpg", "x": 90, "y": 50, "w": 120, "h": 80, "filter": {"gray": true}}
                ]}
            ]}]
        }))
        .unwrap();
        let paths = Paths { root: PathBuf::new(), font_dirs: vec![], system_fonts: false };
        let session = Session::with_files(doc, paths, Arc::new(Fonts::new(&[], false)), files).unwrap();
        assert!(session.problems().is_empty(), "{:?}", session.problems());
        let extras = &session.program.extras;
        assert!(extras.lazy_images.len() >= 5 && extras.lazy_shadows.len() == 2, "pages with pictures to fill in");
        session
    }

    #[test]
    fn a_page_is_drawn_as_it_is_when_the_renderer_scales_its_pictures() {
        let session = pictures();
        let extras = &session.program.extras;
        for n in [1, 2] {
            let page = &session.layout.pages()[n - 1];
            let page = crate::lazy_images::materialize_page(page, &extras.lazy_images, &extras.lazy_shadows, &session.files);
            assert_eq!(crate::effects::has_compositing(&page.frame, &extras.effects), n == 2);
            for scale in [0.31, 0.5, 1.0, 1.39, 2.0, 2.9] {
                let opts = typst_render::RenderOptions { pixel_per_pt: typst::utils::Scalar::new(scale), render_bleed: true };
                let theirs = crate::composite::render_page(&page, &opts, &extras.effects);
                // Drawn anew, then from what was kept.
                for _ in 0..2 {
                    let ours = session.draw(n, scale as f32, true, None).unwrap();
                    assert!(ours.data() == theirs.data(), "page {n} at {scale}");
                }
            }
        }
    }

    #[test]
    fn an_svg_has_the_files_of_the_pictures_typst_can_decode() {
        let session = pictures();
        let extras = &session.program.extras;
        let whole = |name: &str| session.files.read(name).unwrap().to_vec();
        let (jpeg, png, webp) = (whole("photo.jpg"), whole("photo.png"), whole("logo.webp"));
        let cut = |data: &[u8]| data[..data.len() * 2 / 3].to_vec();
        let turned = |data: &[u8]| {
            let mut data = data.to_vec();
            let at = data.len() / 2;
            data[at] ^= 0x15;
            data
        };
        for (jpeg, png, webp, shown) in [
            (jpeg.clone(), png.clone(), webp.clone(), true),
            (cut(&jpeg), cut(&png), cut(&webp), false),
            (turned(&jpeg), turned(&png), turned(&webp), false),
            (b"\xff\xd8\xff\xd9".to_vec(), jpeg, b"RIFF".to_vec(), false),
        ] {
            for (name, data) in [("photo.jpg", jpeg), ("photo.png", png), ("logo.webp", webp)] {
                session.files.give(name, data);
            }
            for (n, bleed) in [(1, true), (2, true), (1, false)] {
                let page = &session.layout.pages()[n - 1];
                let page = crate::lazy_images::materialize_page(page, &extras.lazy_images, &extras.lazy_shadows, &session.files);
                let opts = typst_svg::SvgOptions { render_bleed: bleed, ..Default::default() };
                let theirs = crate::composite::svg_page(&page, &opts, &extras.effects);
                assert!(!shown || !theirs.contains("data:image/svg+xml"), "all pictures show");
                // Put in anew, then from what was kept.
                for _ in 0..2 {
                    assert!(session.svg(n, bleed).unwrap() == theirs, "page {n}, bleed {bleed}, whole {shown}");
                }
            }
        }
    }

    #[test]
    fn a_pdf_is_the_same_whichever_form_its_pictures_go_in() {
        fn bare(frame: &typst::layout::Frame) -> usize {
            use typst::layout::FrameItem;
            use typst::visualize::{ImageKind, RasterFormat};
            let of = |item: &FrameItem| match item {
                FrameItem::Group(group) => bare(&group.frame),
                FrameItem::Image(image, ..) => match image.kind() {
                    ImageKind::Raster(raster) => matches!(raster.format(), RasterFormat::Pixel(_)) as usize,
                    _ => 0,
                },
                _ => 0,
            };
            frame.items().map(|(_, item)| of(item)).sum()
        }
        let session = pictures();
        let extras = &session.program.extras;
        for (ppi, quality) in [(None, None), (Some(60.0), None), (Some(60.0), Some(70))] {
            let made = [0, u64::MAX].map(|limit| {
                let lazy = (&extras.lazy_images, &extras.lazy_shadows);
                let doc = crate::lazy_images::materialize_for_pdf(session.layout().clone(), lazy, &session.files, ppi, quality, limit);
                let pixels: usize = doc.pages().iter().map(|page| bare(&page.frame)).sum();
                (pixels, typst_pdf::pdf(&doc, &typst_pdf::PdfOptions::default()).unwrap())
            });
            assert!(made[0].0 == 0 && made[1].0 >= 4, "{} and {} go as pixels", made[0].0, made[1].0);
            assert!(made[0].1 == made[1].1, "ppi {ppi:?}, quality {quality:?}");
        }
    }
}
