//! Generates the Typst program for a document, with a source map back to
//! the document's nodes.

mod blocks;
mod elements;
mod escape;
mod inline;
mod map;
mod names;
mod pictures;
mod program;
pub mod typ;
mod widgets;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use matenadar_model::style::{Align, Case, LineHeight, Master, NoteColumn, Style, TextStyle};
use matenadar_model::units::num;
use matenadar_model::{Document, Item, Length, Page, Section, Spread};
use typst::syntax::FileId;

use crate::glyphs::{VMetrics, pick, weight_number};
use crate::lazy_images::LazyImageSpec;
use crate::world::{Files, Fonts, Virtual};
use blocks::FlowCx;
use map::{MapMark, Marks};
use names::{Names, Styled};
use program::{Assets, Habits};
use typ::{Palette, push_str_lit, str_lit};

pub use map::{NodeRange, SourceMap};
pub use pictures::clear_caches;
pub(crate) use program::{Extras, Program};

pub const PRELUDE: &str = include_str!("../prelude.typ");

/// One generated Typst source file (e.g. `/@src/design.typ` or `/@src/item-<hash>.typ`).
pub struct GeneratedFile {
    pub id: FileId,
    pub path: String,
    pub source: String,
    pub map: SourceMap,
}

/// Typst program generated from a document, split across files so `comemo`
/// caches untouched design definitions and untouched content items independently.
pub struct Generated {
    /// `main.typ` source text.
    pub main: String,
    /// Design + per-chunk `/@src/*.typ` files.
    pub files: Vec<GeneratedFile>,
    /// Source maps indexed by `FileId` (includes `main.typ` and every `/@src/*.typ`).
    pub maps: HashMap<FileId, SourceMap>,
    /// Things the compiler noticed (missing images, unknown fonts…).
    pub problems: Vec<String>,
    /// Opacity, outlining and clipping, keyed by `<mt-fx-{key:016x}>`.
    pub effects: HashMap<u64, crate::effects::Effect>,
    /// Fixed-height text frames checked for overflow after layout, keyed by `<mt-ov-{key:016x}>`.
    pub overflows: HashMap<u64, (String, f64)>,
    /// Lazy raster image specs keyed by `hash128(placeholder_svg_bytes)`.
    pub lazy_images: HashMap<u128, LazyImageSpec>,
    /// Lazy soft drop shadow specs keyed by `hash128(placeholder_svg_bytes)`.
    pub lazy_shadows: HashMap<u128, crate::blur::ShadowSpec>,
    /// Virtual `/@mt/...` paths referenced by this build (for pruning stale entries).
    pub virt_keys: HashSet<String>,
}

impl Generated {
    /// Concatenates the prelude, design, main header, and item chunks into a single
    /// readable Typst source string with merged `NodeRange`s (used by `source_export` and `source_of`).
    pub fn full_source_with_nodes(&self) -> (String, Vec<NodeRange>) {
        let mut text = String::with_capacity(PRELUDE.len() + self.main.len() + self.files.iter().map(|f| f.source.len()).sum::<usize>());
        let mut nodes = Vec::new();
        text.push_str(PRELUDE);
        text.push('\n');
        // Include main header lines (skip `#import` and `#include` glue lines).
        for line in self.main.lines() {
            if !line.starts_with("#import \"/@src/") && !line.starts_with("#include \"/@src/") {
                text.push_str(line);
                text.push('\n');
            }
        }
        for f in &self.files {
            let base = text.len();
            text.push_str(&f.source);
            text.push('\n');
            if let Some(m) = self.maps.get(&f.id) {
                for n in m.nodes() {
                    nodes.push(NodeRange {
                        id: n.id.clone(),
                        kind: n.kind,
                        src: (n.src.start + base)..(n.src.end + base),
                        placed: n.placed,
                    });
                }
            }
        }
        (text, nodes)
    }

    pub fn full_source(&self) -> String {
        self.full_source_with_nodes().0
    }

    pub fn map_for(&self, id: FileId) -> Option<&SourceMap> {
        self.maps.get(&id)
    }

    /// Extra `(FileId, source)` pairs for `MtWorld::from_sources` / `update_sources`.
    pub fn extra_sources(&self) -> Vec<(FileId, String)> {
        self.files.iter().map(|f| (f.id, f.source.clone())).collect()
    }
}

/// A font size as Typst takes it: a percentage is of the surrounding size.
pub fn font_size(l: Length) -> Length {
    match l {
        Length::Pct(p) => Length::Em(p / 100.0),
        other => other,
    }
}

/// Emits a Typst `#pdf.attach(...)` call embedding `vpath` bytes under `name`.
pub(crate) fn pdf_attach_stmt(
    name: &str,
    vpath: &str,
    mime: Option<&str>,
    description: Option<&str>,
    relationship: Option<&str>,
) -> String {
    let mut args = vec![str_lit(name), format!("read({}, encoding: none)", str_lit(vpath))];
    if let Some(m) = mime.filter(|s| !s.trim().is_empty()) {
        args.push(format!("mime-type: {}", str_lit(m)));
    }
    if let Some(d) = description.filter(|s| !s.trim().is_empty()) {
        args.push(format!("description: {}", str_lit(d)));
    }
    if let Some(rel) = relationship.filter(|r| matches!(*r, "data" | "source" | "alternative" | "supplement")) {
        args.push(format!("relationship: {}", str_lit(rel)));
    }
    format!("#pdf.attach({})\n", args.join(", "))
}

/// Generates the split multi-file Typst program for `doc`, whose pictures and
/// drawings are in `files`. Does NOT clear `virt` upfront so unchanged virtual
/// files keep their `Bytes`/`LazyHash` identity; callers prune via `virt.retain_keys(&gen.virt_keys)`.
pub fn generate(doc: &Document, fonts: &Fonts, virt: &Virtual, files: &Files) -> Generated {
    Program::new(doc, fonts, virt, files).generated()
}

/// The widths of balanced paragraphs, by a hash of all they depend on: kept
/// from one program to the next, for finding one takes many tries.
type Widths = Arc<Mutex<HashMap<u128, Option<f64>>>>;

pub(crate) struct Gen<'a> {
    pub doc: &'a Document,
    pub fonts: &'a Fonts,
    pub virt: &'a Virtual,
    pub assets: Assets<'a>,
    pub pal: Palette<'a>,
    names: Arc<Names>,
    pub out: String,
    map: Marks,
    pub problems: Vec<String>,
    /// What the part being written refers to besides its source.
    pub extras: Extras,
    /// Font metrics by families, weight and slant, and whether no font was found for them.
    metrics: HashMap<(String, u16, bool), (VMetrics, bool)>,
    pub anchors: usize,
    pub chunk_tag: String,
    pub depth: usize,
    /// What the flows and pages before leave set.
    pub flowing: Flowing,
    /// Whether emitted text should get labels and source-map entries.
    pub labels: bool,
    /// Paragraphs are as wide as their text (inside frames fitted to a width).
    pub hug: bool,
    /// Content written to a scratch buffer, waiting to be spliced into the
    /// source: its text, and the source-map entries made while writing it.
    splices: Vec<(String, MapMark, MapMark)>,
    /// The document letter-spaces some text, so runs end with a word joiner
    /// (which keeps the run's last letter tracked; see `inlines`).
    pub tracked: bool,
    /// In the paragraph being written, the plain-text offset of a space that
    /// must not break (the last two words of a `wrap: pretty` paragraph).
    pub nbsp_at: Option<usize>,
    /// The paragraph being written hyphenates (so exceptions apply).
    pub hyphenating: bool,
    /// The opacity of the groups around what is being written, for drawings
    /// (SVG), which fade themselves.
    pub opacity: f64,
    /// Paragraphs the generator makes whose words are another node's (a text
    /// frame's): paragraph id → the node, where in its words they start, and
    /// whether the paragraph is labelled itself.
    pub owners: HashMap<String, (String, usize, bool)>,
    /// The numbers of the figures the design numbers, by figure.
    pub fig_numbers: HashMap<usize, (String, String)>,
    /// The page an element is placed on directly, for frames kept in its
    /// safe zone; taken by the element, so what is inside it doesn't see it.
    pub page_geom: Option<PageGeom>,
    /// Some figure is a full-bleed plate, whose page hides the master's elements.
    pub bleed_plates: bool,
    widths: Widths,
}

/// What one part of the content leaves set for the next.
#[derive(Clone)]
pub(crate) struct Flowing {
    /// The numbering of the pages.
    numbering: Arc<str>,
    /// The note column of the master the current flow runs on.
    pub notes: Option<Arc<NoteColumn>>,
    /// The master of the flow being written (plates escape its margins).
    pub master: Option<Arc<Master>>,
    /// The marker of the block a following margin note sits level with.
    pub margin_anchor: Option<Arc<str>>,
}

impl Default for Flowing {
    fn default() -> Self {
        Self { numbering: "1".into(), notes: None, master: None, margin_anchor: None }
    }
}

impl PartialEq for Flowing {
    fn eq(&self, other: &Self) -> bool {
        let same_master = match (&self.master, &other.master) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        same_master && self.numbering == other.numbering && self.notes == other.notes && self.margin_anchor == other.margin_anchor
    }
}

/// A page's trim and safe zone, in points.
#[derive(Clone, Debug)]
pub struct PageGeom {
    pub w: f64,
    pub h: f64,
    /// The master's margins: top, bottom, inside, outside (or left, right).
    pub margins: [f64; 4],
    pub mirrored: bool,
}

impl PageGeom {
    pub fn of(m: &Master) -> Self {
        let pt = |l: Option<Length>, d: f64| l.and_then(|v| v.pt()).unwrap_or(d);
        let mg = m.margins.clone().unwrap_or_default();
        let mirrored = mg.left.is_none() && mg.right.is_none();
        let (a, b) = if mirrored { (mg.inside, mg.outside) } else { (mg.left, mg.right) };
        PageGeom {
            w: pt(m.width, 432.0),
            h: pt(m.height, 648.0),
            margins: [pt(mg.top, 36.0), pt(mg.bottom, 36.0), pt(a, 36.0), pt(b, 36.0)],
            mirrored,
        }
    }
}

impl<'a> Gen<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        doc: &'a Document,
        fonts: &'a Fonts,
        virt: &'a Virtual,
        files: &'a Files,
        names: Arc<Names>,
        widths: Widths,
        habits: Habits,
        fig_numbers: HashMap<usize, (String, String)>,
    ) -> Self {
        Self {
            doc,
            fonts,
            virt,
            assets: Assets::of(files),
            pal: Palette { names: &doc.design.colors, spots: &doc.design.spots },
            names,
            out: String::with_capacity(32 * 1024),
            map: Marks::default(),
            problems: Vec::new(),
            extras: Extras::default(),
            metrics: HashMap::new(),
            anchors: 0,
            chunk_tag: String::new(),
            depth: 0,
            flowing: Flowing::default(),
            labels: true,
            hug: false,
            splices: Vec::new(),
            tracked: habits.tracked,
            nbsp_at: None,
            hyphenating: false,
            opacity: 1.0,
            owners: HashMap::new(),
            fig_numbers,
            page_geom: None,
            bleed_plates: habits.bleed_plates,
            widths,
        }
    }

    pub fn raw(&mut self, s: &str) {
        self.out.push_str(s);
    }

    /// [`Gen::raw`] with something written into it.
    pub fn put(&mut self, args: fmt::Arguments) {
        fmt::Write::write_fmt(&mut self.out, args).expect("writing to a string");
    }

    /// `body` (a Typst expression) in a labelled box that the effects pass
    /// will find after layout. Content-addressed so inserting/removing an effect
    /// never shifts labels on untouched pages.
    pub fn with_effect(&mut self, body: &str, effect: crate::effects::Effect) -> String {
        let clip_hash = effect.clip.as_ref().map(|c| typst::utils::hash128(&format!("{c:?}")));
        let bclip_hash = effect.backdrop_clip.as_ref().map(|c| typst::utils::hash128(&format!("{c:?}")));
        let key = typst::utils::hash128(&(
            effect.opacity.to_bits(),
            effect.outline,
            clip_hash,
            effect.blend.map(|b| b.as_str()),
            effect.isolate,
            effect.backdrop_blur_pt.map(f64::to_bits),
            bclip_hash,
        )) as u64;
        self.extras.effects.entry(key).or_insert(effect);
        format!("[#box({body})<mt-fx-{key:016x}>]")
    }

    /// Registers an overflow check spec and returns its stable `<mt-ov-{key:016x}>` label suffix.
    pub fn register_overflow(&mut self, id: String, limit: f64) -> String {
        let key = typst::utils::hash128(&(&id, limit.to_bits())) as u64;
        self.extras.overflows.insert(key, (id, limit));
        format!("{key:016x}")
    }

    /// Writes into a scratch buffer and returns what was written. Source-map
    /// entries made meanwhile are moved to the right place by `emit`.
    pub fn capture(&mut self, f: impl FnOnce(&mut Self)) -> String {
        let saved = std::mem::take(&mut self.out);
        let m0 = self.map.mark();
        f(self);
        let content = std::mem::replace(&mut self.out, saved);
        let m1 = self.map.mark();
        self.splices.push((content.clone(), m0, m1));
        content
    }

    /// Appends `text`, which may contain captured content; the source-map
    /// entries of that content are shifted to where it now stands.
    pub fn emit(&mut self, text: &str) {
        let base = self.out.len();
        for (content, m0, m1) in std::mem::take(&mut self.splices) {
            let Some(at) = first(text, &content) else { continue };
            self.map.shift(m0, m1, base + at);
        }
        self.out.push_str(text);
    }

    pub fn problem(&mut self, msg: String) {
        if !self.problems.contains(&msg) {
            self.problems.push(msg);
        }
    }

    /// Records that the source from `start` to here is the node `id`.
    pub fn node(&mut self, id: Option<&str>, kind: &'static str, start: usize) {
        self.push_node(id, kind, start, false);
    }

    pub fn placed_node(&mut self, id: Option<&str>, kind: &'static str, start: usize) {
        self.push_node(id, kind, start, true);
    }

    fn push_node(&mut self, id: Option<&str>, kind: &'static str, start: usize, placed: bool) {
        if let Some(id) = id
            && self.labels
        {
            self.map.add_node(NodeRange { id: id.to_string(), kind, src: start..self.out.len(), placed });
        }
    }

    /// A marker labelled with the node's id, for positions and references,
    /// and what the node's page leaves out (`on_page`).
    pub fn label(&mut self, id: Option<&str>) {
        if let Some(id) = id
            && self.labels
            && label_safe(id)
        {
            self.marker(id);
            if let Some(on) = self.doc.on_page.get(id)
                && !on.hide.is_empty()
            {
                let list: Vec<String> = on.hide.iter().map(|h| str_lit(h)).collect();
                self.put(format_args!("#metadata(({},)) <mt-hide>", list.join(", ")));
            }
        }
    }

    /// The marker alone.
    fn marker(&mut self, id: &str) {
        self.raw("#metadata(");
        push_str_lit(&mut self.out, id);
        self.raw(") <");
        self.raw(id);
        self.raw(">");
    }

    /// The names `on_page.hide` knows a master element by (its id and, for
    /// text, its style), when some node's page hides one of them.
    fn hide_names(&self, e: &matenadar_model::Element) -> Option<Vec<String>> {
        let mut names: Vec<String> = e.id().map(str::to_string).into_iter().collect();
        if let matenadar_model::Element::Text(t) = e
            && let Some(st) = &t.style
        {
            names.push(st.clone());
        }
        let hidden = self.bleed_plates || self.doc.on_page.values().any(|on| on.hide.iter().any(|h| h == "all" || names.contains(h)));
        hidden.then_some(names)
    }

    // ---- The document ----

    /// The design's file (`/@src/design.typ`: styles, spans, masters).
    fn design(&mut self) {
        let doc = self.doc;
        let names = self.names.clone();
        self.raw("#import \"/@src/prelude.typ\": *\n");
        let base = self.style_dict(&names.base.style, false);
        self.put(format_args!("#let mt-base = {base}\n"));
        for (i, name) in doc.design.styles.keys().enumerate() {
            let dict = self.style_dict(names.style(name), false);
            self.put(format_args!("#let mt-st-{i} = {dict}\n"));
        }
        for (i, span) in doc.design.spans.values().enumerate() {
            let dict = self.text_dict(span, None);
            self.put(format_args!("#let mt-sp-{i} = {dict}\n"));
        }
        for (i, name) in doc.design.masters.keys().enumerate() {
            let m = names.master(name).cloned().unwrap_or_default();
            let dict = self.master_dict(&m);
            self.put(format_args!("#let mt-m-{i} = {dict}\n"));
        }
    }

    /// The start of `main.typ`: document metadata, language, attachments,
    /// default page and text.
    fn opening(&mut self) -> String {
        let doc = self.doc;
        let mut main = String::with_capacity(4096);
        main.push_str("#import \"/@src/prelude.typ\": *\n#import \"/@src/design.typ\": *\n");
        let mut doc_args = vec![format!("title: {}", str_lit(&doc.meta.title))];
        if let Some(a) = doc.meta.author.as_deref().filter(|s| !s.is_empty()) {
            doc_args.push(format!("author: {}", str_lit(a)));
        }
        if let Some(s) = doc.meta.subject.as_deref().filter(|s| !s.is_empty()) {
            doc_args.push(format!("description: {}", str_lit(s)));
        }
        if !doc.meta.keywords.is_empty() {
            let kws: Vec<String> = doc.meta.keywords.iter().map(|k| str_lit(k)).collect();
            doc_args.push(format!("keywords: ({},)", kws.join(", ")));
        }
        main.push_str(&format!("#set document({})\n", doc_args.join(", ")));
        if let Some(lang) = doc.meta.lang.as_deref().filter(|s| !s.trim().is_empty()) {
            let mut parts = lang.trim().splitn(2, '-');
            let l = parts.next().unwrap_or("en");
            match parts.next() {
                Some(r) if r.len() == 2 && r.chars().all(|c| c.is_ascii_alphabetic()) => {
                    main.push_str(&format!("#set text(lang: {}, region: {})\n", str_lit(l), str_lit(&r.to_ascii_uppercase())));
                }
                _ => main.push_str(&format!("#set text(lang: {})\n", str_lit(l))),
            }
        }
        if let Some(pdf) = &doc.pdf {
            for att in &pdf.attachments {
                match self.assets.read(&att.src) {
                    Some(bytes) => {
                        let vpath = self.file("bin", bytes.to_vec());
                        main.push_str(&pdf_attach_stmt(&att.name, &vpath, att.mime.as_deref(), att.description.as_deref(), att.relationship.as_deref()));
                    }
                    None => self.problem(format!("missing file \"{}\"", att.src)),
                }
            }
        }
        // Blank pages inserted to start a section on the right side take the first master's size.
        let names = self.names.clone();
        if let Some(m) = doc.design.masters.keys().next().and_then(|name| names.master(name)) {
            let (w, h) = (m.width.unwrap_or(Length::Pt(432.0)), m.height.unwrap_or(Length::Pt(648.0)));
            let h = if m.grow == Some(true) { "auto".to_string() } else { h.typst() };
            let bleed = self.bleed(m);
            main.push_str(&format!("#set page(width: {}, height: {h}, bleed: {bleed}, margin: 0pt)\n", w.typst()));
        }
        main.push_str("#set text(..mt-base.text)\n");
        main
    }

    /// The file of some items of the content (`/@src/item-<tag>.typ`).
    fn items(&mut self, items: &'a [Item], tag: u64) {
        self.chunk_tag = format!("{tag:x}");
        self.anchors = 0;
        self.owners.clear();
        self.splices.clear();
        self.raw("#import \"/@src/prelude.typ\": *\n#import \"/@src/design.typ\": *\n");
        let mut open_master = None;
        for item in items {
            match item {
                Item::Section(s) => self.section(s, &mut open_master),
                Item::Page(p) => self.page(p),
                Item::Spread(s) => self.spread(s),
            }
        }
        if open_master.is_some() {
            self.raw("]\n");
        }
    }

    /// A section, on the pages already open when it continues the one before.
    fn section(&mut self, s: &'a Section, open_master: &mut Option<&'a str>) {
        if let Some(n) = &s.numbering {
            self.flowing.numbering = n.as_str().into();
        }
        let names = self.names.clone();
        let master = names.master(&s.master);
        if s.start.as_deref() != Some("continue") || *open_master != Some(s.master.as_str()) {
            if open_master.is_some() {
                self.raw("]\n");
            }
            let mi = names.master_number(&s.master);
            let gutter = master.and_then(|m| m.gutter).map(|g| g.typst()).unwrap_or_else(|| "12pt".into());
            self.put(format_args!("#page(..mt-m-{mi})[#set columns(gutter: {gutter})\n"));
            self.flowing.notes = master.and_then(|m| m.notes.clone()).map(Arc::new);
            *open_master = Some(&s.master);
        }
        self.flowing.master = master.cloned();
        let start = self.out.len();
        self.put(format_args!(
            "#mt-sec((id: {}, kind: \"section\", title: {}, vars: {}, numbering: {}))",
            str_lit(&s.id),
            str_lit(s.title.as_deref().unwrap_or("")),
            vars(&s.vars),
            str_lit(&self.flowing.numbering.clone())
        ));
        self.label(Some(&s.id));
        if let Some(n) = s.page_from {
            self.put(format_args!("#counter(page).update({n})"));
        }
        self.raw("\n");
        let style = s
            .style
            .as_deref()
            .or_else(|| master.and_then(|m| m.style.as_deref()))
            .or_else(|| self.doc.design.styles.contains_key("body").then_some("body"));
        let style = style.map_or(&names.base, |name| names.styled(name)).clone();
        let width_pt = master.filter(|m| m.columns.unwrap_or(1) <= 1).map(|m| {
            let g = PageGeom::of(m);
            (g.w - g.margins[2] - g.margins[3]).max(0.0)
        });
        self.flow_in(&s.flow, &FlowCx { style, scaled: false, hug: self.hug, width_pt });
        self.put(format_args!("#mt-end({})\n", str_lit(&s.id)));
        self.node(Some(&s.id), "section", start);
    }

    /// The settings a page or spread puts over its master's.
    fn page_over(&self, layers: Option<bool>, fill: Option<&matenadar_model::style::Fill>) -> String {
        let mut over = vec!["margin: 0pt".to_string(), "columns: 1".to_string()];
        if !layers.unwrap_or(false) {
            over.push("background: none".into());
            over.push("foreground: none".into());
        }
        if let Some(f) = fill {
            over.push(format!("fill: {}", self.pal.fill(f)));
        }
        over.join(", ")
    }

    /// A master by name, or the design's first.
    fn master_name(&self, name: Option<&'a str>) -> &'a str {
        name.or_else(|| self.doc.design.masters.keys().next().map(String::as_str)).unwrap_or_default()
    }

    fn page(&mut self, p: &'a Page) {
        if let Some(n) = &p.numbering {
            self.flowing.numbering = n.as_str().into();
        }
        let names = self.names.clone();
        let master = self.master_name(p.master.as_deref());
        let mi = names.master_number(master);
        let over = self.page_over(p.layers, p.fill.as_ref());
        let start = self.out.len();
        let times = p.repeat.as_ref().map(|r| repeat_vars(&p.id, r, &mut self.problems));
        if let Some(list) = &times {
            self.put(format_args!("#for mt-v in ({},) [", list.join(", ")));
        }
        self.put(format_args!("#page(..(mt-m-{mi} + ({over})))["));
        self.put(format_args!(
            "#mt-sec((id: {}, kind: \"page\", title: {}, vars: {}{}, numbering: {}))",
            str_lit(&p.id),
            str_lit(p.title.as_deref().unwrap_or("")),
            vars(&p.vars),
            if times.is_some() { " + mt-v" } else { "" },
            str_lit(&self.flowing.numbering.clone())
        ));
        if times.is_some() {
            self.raw("#if mt-v.n == \"1\" [");
        }
        self.label(Some(&p.id));
        if let Some(n) = p.page_from {
            self.put(format_args!("#counter(page).update({n})"));
        }
        if times.is_some() {
            self.raw("]");
        }
        self.raw("\n");
        let geom = names.master(master).map(|m| PageGeom::of(m));
        for e in &p.elements {
            self.page_geom = geom.clone();
            self.element(e, false);
        }
        self.page_geom = None;
        self.put(format_args!("#mt-end({})]\n", str_lit(&p.id)));
        if times.is_some() {
            self.raw("]\n");
        }
        self.node(Some(&p.id), "page", start);
    }

    fn spread(&mut self, s: &'a Spread) {
        if let Some(n) = &s.numbering {
            self.flowing.numbering = n.as_str().into();
        }
        let names = self.names.clone();
        let master = self.master_name(s.master.as_deref());
        let m = names.master(master).cloned().unwrap_or_default();
        let over = self.page_over(s.layers, s.fill.as_ref());
        let page = format!("#page(..(mt-m-{} + ({over})))[", names.master_number(master));
        let geom = PageGeom::of(&m);
        let start = self.out.len();
        for recto in [false, true] {
            self.raw(&page);
            if !recto {
                self.put(format_args!(
                    "#mt-sec((id: {}, kind: \"spread\", title: {}, vars: {}, numbering: {}))",
                    str_lit(&s.id),
                    str_lit(s.title.as_deref().unwrap_or("")),
                    vars(&s.vars),
                    str_lit(&self.flowing.numbering.clone())
                ));
                self.label(Some(&s.id));
                if let Some(n) = s.page_from {
                    self.put(format_args!("#counter(page).update({n})"));
                }
                self.raw("\n");
            }
            self.spread_part(s, &m, recto);
            for e in if recto { &s.right.elements } else { &s.left.elements } {
                self.page_geom = Some(geom.clone());
                self.element(e, false);
            }
            self.page_geom = None;
            if recto {
                self.put(format_args!("#mt-end({})", str_lit(&s.id)));
            }
            self.raw("]\n");
        }
        self.node(Some(&s.id), "spread", start);
    }

    fn bleed(&self, m: &Master) -> String {
        match m.bleed {
            Some(b) if b.pt().unwrap_or(0.0) > 0.0 => {
                format!("(top: {b}, bottom: {b}, outside: {b}, inside: 0pt)", b = b.typst())
            }
            _ => "0pt".into(),
        }
    }

    fn master_dict(&mut self, m: &Master) -> String {
        let mut parts = Vec::new();
        parts.push(format!("width: {}", m.width.unwrap_or(Length::Pt(432.0)).typst()));
        parts.push(if m.grow == Some(true) { "height: auto".into() } else { format!("height: {}", m.height.unwrap_or(Length::Pt(648.0)).typst()) });
        parts.push(format!("bleed: {}", self.bleed(m)));
        let mg = m.margins.clone().unwrap_or_default();
        let z = Length::Pt(36.0);
        if mg.left.is_some() || mg.right.is_some() {
            parts.push(format!(
                "margin: (top: {}, bottom: {}, left: {}, right: {})",
                mg.top.unwrap_or(z).typst(),
                mg.bottom.unwrap_or(z).typst(),
                mg.left.unwrap_or(z).typst(),
                mg.right.unwrap_or(z).typst()
            ));
        } else {
            parts.push(format!(
                "margin: (top: {}, bottom: {}, inside: {}, outside: {})",
                mg.top.unwrap_or(z).typst(),
                mg.bottom.unwrap_or(z).typst(),
                mg.inside.unwrap_or(z).typst(),
                mg.outside.unwrap_or(z).typst()
            ));
        }
        parts.push("binding: left".into());
        parts.push(format!("columns: {}", m.columns.unwrap_or(1)));
        if let Some(f) = &m.fill {
            parts.push(format!("fill: {}", self.pal.fill(f)));
        }
        parts.push("header: none".into());
        parts.push("footer: none".into());
        for (key, list) in [("background", &m.background), ("foreground", &m.foreground)] {
            if list.is_empty() {
                parts.push(format!("{key}: none"));
                continue;
            }
            let saved = std::mem::take(&mut self.out);
            let labels = std::mem::replace(&mut self.labels, false);
            self.raw("[");
            for e in list {
                if let Some(names) = self.hide_names(e) {
                    let at = self.out.len();
                    self.element(e, false);
                    let body = self.out.split_off(at);
                    let names: String = names.iter().map(|n| format!("{}, ", str_lit(n))).collect();
                    self.put(format_args!("#context if not mt-hidden(({names})) [{body}]\n"));
                } else {
                    self.element(e, false);
                }
            }
            self.raw("]");
            self.labels = labels;
            let body = std::mem::replace(&mut self.out, saved);
            // Page layers are drawn from the bleed's corner; shift them so
            // their elements are placed from the trim's, like everything else.
            let b = m.bleed.and_then(|b| b.pt()).unwrap_or(0.0);
            let shifted = if b > 0.0 {
                format!(
                    "context place(top + left, dx: if calc.odd(here().page()) {{ 0pt }} else {{ {b}pt }}, dy: {b}pt, box({body}))",
                    b = matenadar_model::units::num(b)
                )
            } else {
                body
            };
            parts.push(format!("{key}: {shifted}"));
        }
        format!("({})", parts.join(", "))
    }

    // ---- Styles ----

    /// The paragraph style of a name (the base for an unknown one).
    fn styled(&self, name: &str) -> Styled {
        self.names.styled(name).clone()
    }

    /// The paragraph style of a name with local overrides.
    fn styled_with(&mut self, name: &str, set: Option<&Style>) -> Styled {
        match set {
            None => self.styled(name),
            Some(over) => {
                let style = self.names.style(name).with(over);
                Styled::made(self.style_dict(&style, false), style)
            }
        }
    }

    pub fn span_var(&self, name: &str) -> String {
        self.names.span(name).unwrap_or("(text: (:), wrap: none)").to_string()
    }

    /// Font families of a stack, with the design's named stacks expanded.
    pub fn families(&self, t: &TextStyle) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(stack) = &t.font {
            for f in stack.families() {
                match self.doc.design.fonts.get(f) {
                    Some(named) => out.extend(named.families().into_iter().map(str::to_string)),
                    None => out.push(f.to_string()),
                }
            }
        }
        // A family named as designers name it, by the name Typst knows it by.
        out.into_iter().map(|f| self.fonts.resolve(&f).unwrap_or(f)).collect()
    }

    pub fn metrics(&mut self, t: &TextStyle) -> VMetrics {
        let fams = self.families(t);
        let weight = t.weight.as_ref().map(weight_number).unwrap_or(400);
        let italic = t.italic.unwrap_or(false);
        let key = (fams.join(","), weight, italic);
        let known = self.metrics.get(&key).copied();
        let (m, missing) = known.unwrap_or_else(|| {
            let m = match pick(self.fonts, &fams, weight, italic) {
                Some(f) => (VMetrics::of(&f), false),
                None => {
                    let fallback = pick(self.fonts, &["Libertinus Serif".to_string()], 400, false);
                    (fallback.map(|f| VMetrics::of(&f)).unwrap_or(VMetrics::DEFAULT), !fams.is_empty())
                }
            };
            self.metrics.insert(key, m);
            m
        });
        if missing {
            self.problem(format!("no font found for {}", fams.join(", ")));
        }
        m
    }

    /// `text` settings and wrappers (case, underline) of a character style.
    /// With a line height (in em), adds the top and bottom edges that make
    /// lines sit that far apart, CSS-style.
    pub fn text_dict(&mut self, t: &TextStyle, line_height_em: Option<f64>) -> String {
        let mut tx = Vec::new();
        let fams = self.families(t);
        if !fams.is_empty() {
            tx.push(format!("font: ({},)", fams.iter().map(|f| str_lit(f)).collect::<Vec<_>>().join(", ")));
        }
        if let Some(s) = &t.size {
            tx.push(format!("size: {}", font_size(*s).typst()));
        }
        if let Some(w) = &t.weight {
            match w {
                serde_json::Value::Number(n) => tx.push(format!("weight: {}", n.as_f64().unwrap_or(400.0) as i64)),
                serde_json::Value::String(s) => tx.push(format!("weight: {}", str_lit(s))),
                _ => {}
            }
        }
        if let Some(i) = t.italic {
            tx.push(format!("style: {}", if i { "\"italic\"" } else { "\"normal\"" }));
        }
        if let Some(s) = t.stretch {
            tx.push(format!("stretch: {}%", num(s)));
        }
        if let Some(tr) = &t.tracking {
            tx.push(format!("tracking: {}", tr.typst()));
        }
        if let Some(ws) = &t.word_spacing {
            tx.push(format!("spacing: 100% + {}", ws.typst()));
        }
        if let Some(c) = &t.color {
            tx.push(format!("fill: {}", self.pal.color(c)));
        }
        if let Some(f) = &t.features {
            let feats: Vec<String> = f
                .iter()
                .map(|f| {
                    let (tag, val) = match f.strip_prefix('-') {
                        Some(t) => (t.to_string(), "0".to_string()),
                        None => match f.split_once('=') {
                            Some((t, v)) => (t.to_string(), v.to_string()),
                            None => (f.clone(), "1".to_string()),
                        },
                    };
                    format!("{}: {val}", str_lit(&tag))
                })
                .collect();
            if !feats.is_empty() {
                tx.push(format!("features: ({})", feats.join(", ")));
            }
        }
        if let Some(b) = &t.baseline {
            tx.push(format!("baseline: -{}", b.typst()));
        }
        if let Some(lang) = &t.lang {
            push_lang(&mut tx, lang);
        }
        if let Some(h) = t.hyphenate {
            tx.push(format!("hyphenate: {h}"));
        }
        match t.ligatures {
            Some(l) => tx.push(format!("ligatures: {l}")),
            // Letter-spaced text drops its ligatures, as CSS and InDesign do.
            None if t.tracking.is_some_and(|tr| tr != Length::ZERO) => tx.push("ligatures: false".into()),
            None => {}
        }
        if let Some(o) = t.overhang {
            tx.push(format!("overhang: {o}"));
        }
        if let Some(s) = &t.outline {
            tx.push(format!("stroke: {}", self.pal.stroke(s, false)));
        }
        if let Some(v) = &t.variations
            && !v.is_empty()
        {
            let axes: Vec<String> = v.iter().map(|(k, val)| format!("{}: {}", str_lit(k), num(*val))).collect();
            tx.push(format!("variations: ({})", axes.join(", ")));
        }
        // A paragraph's line height comes in as `line_height_em`; a run's
        // own `line_height` sets the edges of that run alone.
        let run_lh = if line_height_em.is_none() { t.line_height } else { None };
        if let Some(LineHeight::Length(l)) = run_lh
            && l.resolve(0.0, 0.0) == 0.0
        {
            // A run that never opens its line.
            tx.push("top-edge: 0pt".into());
            tx.push("bottom-edge: 0pt".into());
        } else if let Some(LineHeight::Factor(f)) = run_lh
            && f == 0.0
        {
            tx.push("top-edge: 0pt".into());
            tx.push("bottom-edge: 0pt".into());
        } else if let Some(lh) = line_height_em.or_else(|| {
            let size = t.size.map(font_size).and_then(|s| s.pt()).unwrap_or(0.0);
            match run_lh {
                Some(LineHeight::Factor(f)) => Some(f),
                Some(LineHeight::Length(l)) if size > 0.0 => Some(l.resolve(size, size * 100.0) / size),
                _ => None,
            }
        }) {
            let mut m = self.metrics(t);
            let size = t.size.map(font_size).and_then(|s| s.pt()).filter(|s| *s > 0.0);
            // Browsers round a font's ascent and descent to whole CSS pixels
            // before sharing out the leading; do the same where the size is known.
            if let Some(size) = size {
                let px = size / 0.75;
                m.ascender = (m.ascender * px).round() / px;
                m.descender = (m.descender * px).round() / px;
            }
            let half = (lh - (m.ascender + m.descender)) / 2.0;
            // In em, so a larger run opens its line in proportion, as CSS does.
            tx.push(format!("top-edge: {}em", num(m.ascender + half)));
            tx.push(format!("bottom-edge: -{}em", num(m.descender + half)));
        }
        let mut wrap = Vec::new();
        match t.case {
            Some(Case::Upper) => wrap.push("upper(b)"),
            Some(Case::Lower) => wrap.push("lower(b)"),
            Some(Case::SmallCaps) => wrap.push("smallcaps(b)"),
            Some(Case::AllSmallCaps) => wrap.push("smallcaps(all: true, b)"),
            _ => {}
        }
        if t.underline == Some(true) {
            wrap.push("underline(b)");
        }
        if t.strike == Some(true) {
            wrap.push("strike(b)");
        }
        let halo = t.halo.as_ref().map(|h| self.pal.stroke(h, false)).filter(|h| h != "none");
        let wrap = if wrap.is_empty() && halo.is_none() {
            "none".to_string()
        } else {
            let mut expr = "b".to_string();
            for w in wrap {
                expr = w.replace("(b)", &format!("({expr})")).replace(", b)", &format!(", {expr})"));
            }
            if let Some(h) = halo {
                expr = format!("mt-halo({h}, {expr})");
            }
            format!("b => {expr}")
        };
        format!("(text: ({}), wrap: {wrap})", if tx.is_empty() { ":".into() } else { tx.join(", ") })
    }

    /// How far below a paragraph's top its first baseline sits, in points
    /// (the top edge of the CSS line box `text_dict` sets up).
    pub fn first_baseline(&mut self, s: &Style) -> f64 {
        let size = s.text.size.map_or(11.0, |l| font_size(l).resolve(11.0, 0.0));
        let mut m = self.metrics(&s.text);
        let px = size / 0.75;
        m.ascender = (m.ascender * px).round() / px;
        m.descender = (m.descender * px).round() / px;
        let lh = match s.text.line_height {
            Some(LineHeight::Factor(f)) => f,
            Some(LineHeight::Length(l)) => l.resolve(size, size * 100.0) / size,
            None => m.ascender + m.descender,
        };
        let half = (lh - (m.ascender + m.descender)) / 2.0;
        (m.ascender + half) * size
    }

    /// A paragraph style as the dictionary `mt-par` reads.
    pub fn style_dict(&mut self, s: &Style, _scaled: bool) -> String {
        let mut t = s.text.clone();
        if t.lang.is_none()
            && let Some(lang) = &self.doc.meta.lang
        {
            t.lang = Some(lang.clone());
        }
        let size = t.size.map_or(11.0, |l| font_size(l).resolve(11.0, 0.0));
        let lh_em = match s.text.line_height {
            Some(LineHeight::Factor(f)) => Some(f),
            Some(LineHeight::Length(l)) => Some(l.resolve(size, size * 100.0) / size),
            None => {
                let m = self.metrics(&t);
                Some(m.ascender + m.descender)
            }
        };
        let text = self.text_dict(&t, lh_em);
        let em = |l: &Option<Length>| l.map(|l| matenadar_model::units::num(l.resolve(size, 0.0)) + "pt");
        let inner = text.strip_prefix('(').and_then(|t| t.strip_suffix(')')).unwrap_or(&text).to_string();
        let mut parts = vec![inner];
        if let Some(v) = em(&s.space_before) {
            parts.push(format!("above: {v}"));
        }
        if let Some(v) = em(&s.space_after) {
            parts.push(format!("below: {v}"));
        }
        if let Some(i) = &s.indent {
            parts.push(format!("indent: {}", i.typst()));
        }
        if s.indent_first == Some(true) {
            parts.push("indent-first: true".into());
        }
        if let Some(h) = &s.hanging {
            parts.push(format!("hanging: {}", h.typst()));
        }
        if let Some(v) = em(&s.margin_left) {
            parts.push(format!("left: {v}"));
        }
        if let Some(v) = em(&s.margin_right) {
            parts.push(format!("right: {v}"));
        }
        let align = match s.align {
            Some(Align::Left) | None => "left",
            Some(Align::Right) => "right",
            Some(Align::Center) => "center",
            Some(Align::Justify) => "justify",
            Some(Align::Outside) => "outside",
            Some(Align::Inside) => "inside",
        };
        parts.push(format!("align: \"{align}\""));
        if s.keep_with_next == Some(true) {
            parts.push("sticky: true".into());
        }
        if s.keep_together == Some(true) {
            parts.push("breakable: false".into());
        }
        if s.allow_widows == Some(true) || s.allow_orphans == Some(true) {
            parts.push(format!(
                "costs: (widow: {}, orphan: {})",
                if s.allow_widows == Some(true) { "0%" } else { "100%" },
                if s.allow_orphans == Some(true) { "0%" } else { "100%" }
            ));
        }
        if let Some(f) = &s.fill {
            parts.push(format!("fill: {}", self.pal.fill(f)));
        }
        if let Some(i) = &s.inset {
            parts.push(format!("inset: {}", typ::insets(i, false)));
        }
        for (key, rule) in [("rule-above", &s.rule_above), ("rule-below", &s.rule_below)] {
            if let Some(r) = rule {
                let stroke = r.stroke.as_ref().map(|st| self.pal.stroke(st, false)).unwrap_or_else(|| "0.5pt".into());
                let width = r.width.map(|w| w.typst()).unwrap_or_else(|| "100%".into());
                let gap = r.gap.map(|g| g.typst()).unwrap_or_else(|| "4pt".into());
                parts.push(format!("{key}: (stroke: {stroke}, width: {width}, gap: {gap})"));
            }
        }
        if s.balance == Some(true) {
            parts.push("balance: true".into());
        }
        match s.linebreaks.as_deref() {
            Some("optimized") | Some("simple") => parts.push(format!("linebreaks: {}", str_lit(s.linebreaks.as_deref().unwrap()))),
            _ => {}
        }
        if let Some(j) = &s.justification {
            let lim = |l: &Option<matenadar_model::style::Limits>, min: &str, max: &str| {
                let l = l.unwrap_or_default();
                format!(
                    "(min: {}, max: {})",
                    l.min.map(|v| v.typst()).unwrap_or_else(|| min.into()),
                    l.max.map(|v| v.typst()).unwrap_or_else(|| max.into())
                )
            };
            parts.push(format!(
                "limits: (spacing: {}, tracking: {})",
                lim(&j.spacing, "66.67%", "150%"),
                lim(&j.tracking, "0em", "0em")
            ));
        }
        if let Some(dc) = &s.drop_cap {
            let mut d = vec![format!("lines: {}", dc.lines)];
            let mut dt = TextStyle::default();
            if dc.font.is_some() {
                dt.font = dc.font.clone();
            }
            dt.color = dc.color.clone();
            dt.weight = dc.weight.clone();
            let fams = self.families(&dt);
            if !fams.is_empty() {
                d.push(format!("font: ({},)", fams.iter().map(|f| str_lit(f)).collect::<Vec<_>>().join(", ")));
            }
            if let Some(c) = &dc.color {
                d.push(format!("fill: {}", self.pal.color(c)));
            }
            if let Some(w) = &dc.weight {
                d.push(format!("weight: {}", weight_number(w)));
            }
            d.push(format!("gap: {}", dc.gap.map(|g| g.typst()).unwrap_or_else(|| "0.15em".into())));
            d.push(format!("lh: {}", num(lh_em.unwrap_or(1.2))));
            parts.push(format!("drop: ({})", d.join(", ")));
        }
        format!("({})", parts.join(", "))
    }
}

/// Each time's vars for a repeated page: `n`, `date` with dates, and that
/// time's own.
fn repeat_vars(id: &str, r: &matenadar_model::Repeat, problems: &mut Vec<String>) -> Vec<String> {
    let first = r.dates.as_ref().and_then(|d| match matenadar_model::parse_date(&d.from) {
        Some((y, m, day)) => Some((matenadar_model::days_from_civil(y, m, day), d.step.unwrap_or(1))),
        None => {
            problems.push(format!("{id}: repeat.dates.from must be a date, YYYY-MM-DD"));
            None
        }
    });
    (0..r.times())
        .map(|i| {
            let mut v = IndexMap::new();
            v.insert("n".to_string(), (i + 1).to_string());
            if let Some((day0, step)) = first {
                let (y, m, d) = matenadar_model::civil_from_days(day0 + i as i64 * step);
                v.insert("date".to_string(), format!("{y:04}-{m:02}-{d:02}"));
            }
            if let Some(own) = r.vars.get(i) {
                v.extend(own.iter().map(|(k, val)| (k.clone(), val.clone())));
            }
            vars(&v)
        })
        .collect()
}

fn vars(v: &IndexMap<String, String>) -> String {
    if v.is_empty() {
        return "(:)".into();
    }
    format!("({})", v.iter().map(|(k, val)| format!("{}: {}", str_lit(k), str_lit(val))).collect::<Vec<_>>().join(", "))
}

fn push_lang(tx: &mut Vec<String>, lang: &str) {
    match lang.split_once('-') {
        Some((l, r)) => {
            tx.push(format!("lang: {}", str_lit(&l.to_lowercase())));
            if r.len() == 2 {
                tx.push(format!("region: {}", str_lit(&r.to_lowercase())));
            }
        }
        None => tx.push(format!("lang: {}", str_lit(&lang.to_lowercase()))),
    }
}

/// Where `part` first stands in `text`, as `str::find` tells, which studies
/// all of a part before it looks: too much for a long one seldom repeated.
fn first(text: &str, part: &str) -> Option<usize> {
    let start = &part[..part.floor_char_boundary(16)];
    let mut from = 0;
    for _ in 0..8 {
        let at = from + text[from..].find(start)?;
        if text[at..].starts_with(part) {
            return Some(at);
        }
        from = at + start.chars().next()?.len_utf8();
    }
    text[from..].find(part).map(|at| from + at)
}

/// Whether an id can be written as a Typst label (`<id>`).
pub fn label_safe(id: &str) -> bool {
    let mut chars = id.chars();
    chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
        && id.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
}

#[cfg(test)]
mod tests {
    use super::first;

    #[test]
    fn a_part_is_found_where_it_first_stands() {
        let mut seed = 7u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) as usize % n
        };
        for round in 0..20_000 {
            let letters = if round % 2 == 0 { ['a', 'b', 'ա', '→'] } else { ['a', 'a', 'a', '→'] };
            let text: String = (0..next(90)).map(|_| letters[next(4)]).collect();
            let part: String = if round % 3 == 0 {
                (0..next(24)).map(|_| letters[next(4)]).collect()
            } else {
                let skip = next(40);
                text.chars().skip(skip).take(next(40)).collect()
            };
            assert_eq!(first(&text, &part), text.find(&part), "{part:?} in {text:?}");
        }
    }
}
