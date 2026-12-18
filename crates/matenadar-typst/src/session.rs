use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use matenadar_model::{Document, Op};
use serde::Serialize;
use typst::foundations::Label;
use typst::introspection::Introspector;
use typst::layout::{Abs, Frame, FrameItem, Point, Size as TypstSize, Transform};
use typst::syntax::{FileId, Span, SyntaxKind, SyntaxNode};
use typst::utils::PicoStr;
use typst_layout::{PagedDocument, PagedIntrospector};

use crate::generate::{Generated, generate};
use crate::world::{Files, Fonts, MtWorld, Virtual};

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
    doc: Document,
    paths: Paths,
    files: Files,
    fonts: Arc<Fonts>,
    virt: Virtual,
    generated: Generated,
    world: MtWorld,
    layout: PagedDocument,
    /// Cached `Span -> SpanLoc` index across all generated source files (built lazily in O(CST)).
    span_index: OnceLock<HashMap<Span, SpanLoc>>,
    /// Each page's print and frame prints, populated lazily before the first `apply_all`.
    prints_state: OnceLock<(Vec<u128>, Prints)>,
    warnings: Vec<String>,
    compile_time: Duration,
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
        let generated = generate(&doc, &fonts, &virt, &files);
        let world = MtWorld::from_sources(generated.main.clone(), generated.extra_sources(), files.clone(), fonts.clone(), virt.clone());
        let start = Stopwatch::start();
        let (layout, warnings) = compile(&world)?;
        let layout = crate::effects::apply(layout, &generated.effects);
        let compile_time = start.elapsed();
        virt.retain_keys(&generated.virt_keys);
        Ok(Self {
            doc,
            paths,
            files,
            fonts,
            virt,
            generated,
            world,
            layout,
            span_index: OnceLock::new(),
            prints_state: OnceLock::new(),
            warnings,
            compile_time,
        })
    }

    /// O(1) span-to-source-offset index built once per compile across all content source files.
    pub(crate) fn span_index(&self) -> &HashMap<Span, SpanLoc> {
        self.span_index.get_or_init(|| {
            let mut map = HashMap::new();
            for f in &self.generated.files {
                if let Some(src) = self.world.source_by_id(f.id) {
                    walk_syntax_spans(f.id, src.root(), 0, &mut map);
                }
            }
            let main = self.world.main_source();
            walk_syntax_spans(main.id(), main.root(), 0, &mut map);
            map
        })
    }

    pub fn document(&self) -> &Document {
        &self.doc
    }

    pub fn layout(&self) -> &PagedDocument {
        &self.layout
    }

    pub fn world(&self) -> &MtWorld {
        &self.world
    }

    pub fn generated(&self) -> &Generated {
        &self.generated
    }

    /// The generated program, for debugging the engine itself.
    pub fn source(&self) -> String {
        self.generated.full_source()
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
        &self.generated.problems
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
        let (doc, mut inverses) = self.doc.applied(ops).map_err(|e| EngineError(e.to_string()))?;
        inverses.reverse();
        let generated = generate(&doc, &self.fonts, &self.virt, &self.files);
        self.world.update_sources(&generated.main, generated.extra_sources());
        let start = Stopwatch::start();
        match compile(&self.world) {
            Ok((layout, warnings)) => {
                let layout = crate::effects::apply(layout, &generated.effects);
                let compile = start.elapsed();
                let (prev_hashes, prev_prints) = self
                    .prints_state
                    .get_or_init(|| page_prints(&self.layout, &Prints::new()));
                let (hashes, prints) = page_prints(&layout, prev_prints);
                let changed_pages = (0..hashes.len()).filter(|&i| prev_hashes.get(i) != Some(&hashes[i])).map(|i| i + 1).collect();
                self.virt.retain_keys(&generated.virt_keys);
                self.doc = doc;
                self.generated = generated;
                self.layout = layout;
                self.span_index = OnceLock::new();
                let next_prints = OnceLock::new();
                let _ = next_prints.set((hashes, prints));
                self.prints_state = next_prints;
                self.warnings = warnings;
                self.compile_time = compile;
                Ok(Changes { inverses, changed_pages, page_count: self.layout.pages().len(), compile })
            }
            Err(e) => {
                self.world.update_sources(&self.generated.main, self.generated.extra_sources());
                self.virt.retain_keys(&self.generated.virt_keys);
                Err(e)
            }
        }
    }

    /// The node and plain-text offset under a point on a page (1-based
    /// page, points from the trim's top-left corner).
    pub fn locate(&self, page: usize, x_pt: f64, y_pt: f64) -> Option<(String, usize)> {
        let p = self.layout.pages().get(page.checked_sub(1)?)?;
        let spans = self.span_index();
        let mut best_text: Option<(f64, String, usize)> = None;
        let mut best_other: Option<(f64, String)> = None;
        locate_in_frame(
            &p.frame,
            Transform::identity(),
            x_pt,
            y_pt,
            spans,
            &self.generated,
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
        let intro = self.layout.introspector();
        let loc = intro.query_label(label).ok()?.location()?;
        let pos = PagedIntrospector::position(intro, loc)?;
        Some((pos.page.get(), pos.point.x.to_pt(), pos.point.y.to_pt()))
    }

    /// The program the engine generated, and where each node is in it, in
    /// UTF-16 code units (as JavaScript counts); `prelude` is the length of
    /// Matenadar's own definitions at its start.
    pub fn source_export(&self) -> SourceExport {
        let (text, nodes) = self.generated.full_source_with_nodes();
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
        // Sections and pages mark their first page (`<mt-sec>`).
        let intro = self.layout.introspector();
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
        let items_by_id: HashMap<&str, &matenadar_model::Item> = self.doc.content.iter().map(|c| (c.id(), c)).collect();
        let pt = |l: Option<matenadar_model::Length>, d: f64| l.and_then(|l| l.pt()).unwrap_or(d);
        self.layout
            .pages()
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let page = i + 1;
                let item = starts.iter().rev().find(|s| s.0 <= page).map(|s| s.1.clone());
                let item_ref = item.as_deref().and_then(|id| items_by_id.get(id).copied());
                let master = item_ref.and_then(|c| c.master().map(str::to_string));
                let notes = item_ref.and_then(|c| c.notes()).map(matenadar_model::Notes::plain_text);
                let margins = master.as_deref().and_then(|m| self.doc.design.master(m)).map(|m| {
                    let mg = m.margins.unwrap_or_default();
                    let recto = page % 2 == 1;
                    let (inside, outside) = match (mg.left, mg.right) {
                        (None, None) => (pt(mg.inside, 36.0), pt(mg.outside, 36.0)),
                        (l, r) if recto => (pt(l, 36.0), pt(r, 36.0)),
                        (l, r) => (pt(r, 36.0), pt(l, 36.0)),
                    };
                    Margins { top: pt(mg.top, 36.0), bottom: pt(mg.bottom, 36.0), inside, outside }
                });
                PageInfo {
                    page,
                    label: p.number.to_string(),
                    side: if page % 2 == 1 { "recto" } else { "verso" },
                    item,
                    master,
                    trim: Size { w: p.frame.width().to_pt(), h: p.frame.height().to_pt() },
                    bleed: Sides { top: p.bleed.top.to_pt(), right: p.bleed.right.to_pt(), bottom: p.bleed.bottom.to_pt(), left: p.bleed.left.to_pt() },
                    margins,
                    notes,
                }
            })
            .collect()
    }

    /// Speaker notes for 1-based `page`, if the owning page, section, or spread has any.
    pub fn notes(&self, page: usize) -> Option<String> {
        self.pages().into_iter().find(|p| p.page == page).and_then(|p| p.notes)
    }

    /// The font faces the layout drew with, and where each came from: what
    /// another engine (the browser's) needs to lay the document out the same.
    pub fn fonts_used(&self) -> Vec<UsedFont> {
        fn visit(frame: &typst::layout::Frame, page: usize, out: &mut Vec<(typst::text::Font, usize)>) {
            for (_, item) in frame.items() {
                match item {
                    typst::layout::FrameItem::Group(g) => visit(&g.frame, page, out),
                    typst::layout::FrameItem::Text(t) => {
                        let font = t.font.font();
                        if !out.iter().any(|(f, p)| f == font && *p == page) {
                            out.push((font.clone(), page));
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
        let mut out: Vec<(typst::text::Font, UsedFont)> = Vec::new();
        for (font, page) in seen {
            if let Some((_, used)) = out.iter_mut().find(|(f, _)| *f == font) {
                used.pages.push(page);
                continue;
            }
            let info = font.info();
            let file = self.fonts.file_of(&font);
            out.push((
                font.clone(),
                UsedFont {
                    family: info.family.clone(),
                    weight: info.variant.weight.to_number(),
                    italic: info.variant.style != typst::text::FontStyle::Normal,
                    stretch: info.variant.stretch.to_ratio().get() * 100.0,
                    file: file.as_ref().map(|f| f.0.display().to_string()),
                    index: file.map(|f| f.1),
                    pages: vec![page],
                },
            ));
        }
        out.into_iter().map(|(_, u)| u).collect()
    }

    /// One hash per page, equal wherever the engine runs when the pages are
    /// the same (the browser's build and the command line's).
    pub fn fingerprints(&self) -> Vec<String> {
        self.layout
            .pages()
            .iter()
            .map(|p| {
                format!(
                    "{:032x}",
                    print_of(&p.frame, &self.generated.lazy_images, &self.generated.lazy_shadows, &self.generated.effects, &self.files)
                )
            })
            .collect()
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
            self.doc.pdf.as_ref().map(|p| p.resolved_standards()).unwrap_or_default()
        };
        let standards = parse_pdf_standards(&std_names)?;
        let tagged = opts
            .tagged
            .or_else(|| self.doc.pdf.as_ref().and_then(|p| p.tagged))
            .unwrap_or(true);
        let max_ppi = opts
            .max_ppi
            .or_else(|| self.doc.print.as_ref().and_then(|p| p.max_ppi).map(|v| v as f32));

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
            let main = format!("{}\n{extra}", self.generated.main);
            let world = MtWorld::from_sources(main, self.generated.extra_sources(), self.files.clone(), self.fonts.clone(), virt);
            let (layout, _) = compile(&world)?;
            Some(crate::effects::apply(layout, &self.generated.effects))
        };

        // Materialize lazy raster images and soft shadows (applying filter, mask,
        // opacity, max_ppi, and jpeg_quality in one parallel pass on native).
        if !self.generated.lazy_images.is_empty() || !self.generated.lazy_shadows.is_empty() {
            let base = export_layout.take().unwrap_or_else(|| self.layout.clone());
            export_layout = Some(crate::lazy_images::materialize_document_for_pdf(
                base,
                &self.generated.lazy_images,
                &self.generated.lazy_shadows,
                &self.files,
                max_ppi,
                opts.jpeg_quality,
            ));
        }

        // Also handle any non-lazy raster images if max_ppi or jpeg_quality was requested.
        if (max_ppi.is_some() || opts.jpeg_quality.is_some()) && self.generated.lazy_images.is_empty() {
            let base = export_layout.take().unwrap_or_else(|| self.layout.clone());
            export_layout = Some(crate::resample::downsample_document_with_options(base, max_ppi, opts.jpeg_quality));
        }

        // Prepare blend modes, isolated group opacity, and backdrop blur for PDF export
        // (zero-cost passthrough when no page uses compositing effects).
        if !self.generated.effects.is_empty() {
            let base = export_layout.take().unwrap_or_else(|| self.layout.clone());
            export_layout = Some(crate::composite::prepare_document_for_pdf(base, &self.generated.effects, max_ppi));
        }

        let has_attachments = !opts.attachments.is_empty()
            || self.doc.pdf.as_ref().is_some_and(|p| !p.attachments.is_empty());
        let needs_date = has_attachments || std_names.iter().any(|s| s.trim().to_ascii_lowercase().starts_with("a-"));
        let timestamp = match opts.timestamp.as_deref() {
            Some(ts) => Some(parse_pdf_timestamp(ts)?),
            None if needs_date => Some(typst_pdf::Timestamp::new_utc(
                typst::foundations::Datetime::from_ymd_hms(2026, 1, 1, 0, 0, 0).expect("valid fallback date"),
            )),
            None => None,
        };

        let target = export_layout.as_ref().unwrap_or(&self.layout);
        let typst_opts = typst_pdf::PdfOptions {
            ident: typst::foundations::Smart::Custom(self.doc.meta.title.clone()),
            timestamp,
            standards,
            tagged,
            ..Default::default()
        };
        typst_pdf::pdf(target, &typst_opts).map_err(diagnostics)
    }

    fn materialized_page(&self, page: usize) -> Option<typst_layout::Page> {
        let p = self.layout.pages().get(page.checked_sub(1)?)?;
        Some(crate::lazy_images::materialize_page(
            p,
            &self.generated.lazy_images,
            &self.generated.lazy_shadows,
            &self.files,
        ))
    }

    pub fn svg(&self, page: usize, bleed: bool) -> Option<String> {
        let p = self.materialized_page(page)?;
        Some(crate::composite::svg_page(
            &p,
            &typst_svg::SvgOptions { render_bleed: bleed, ..Default::default() },
            &self.generated.effects,
        ))
    }

    /// A page as PNG at `dpi` dots per inch. Below 200 dpi the page is drawn
    /// at twice the size and scaled down, for smooth edges: small type, hairlines
    /// and QR codes stay legible on screen.
    pub fn png(&self, page: usize, dpi: f32, bleed: bool) -> Option<Vec<u8>> {
        let p = self.materialized_page(page)?;
        let factor = if dpi < 200.0 { 2.0 } else { 1.0 };
        let opts = typst_render::RenderOptions { pixel_per_pt: typst::utils::Scalar::new((dpi * factor / 72.0).into()), render_bleed: bleed };
        let pixmap = crate::composite::render_page(&p, &opts, &self.generated.effects);
        if factor == 1.0 { pixmap.encode_png().ok() } else { halve(&pixmap)?.encode_png().ok() }
    }
}

impl Session {
    /// A page as straight (not premultiplied) RGBA pixels, `scale` pixels
    /// per point, for a canvas: (width, height, pixels).
    pub fn rgba(&self, page: usize, scale: f32, bleed: bool) -> Option<(u32, u32, Vec<u8>)> {
        let p = self.materialized_page(page)?;
        let opts = typst_render::RenderOptions { pixel_per_pt: typst::utils::Scalar::new(scale.into()), render_bleed: bleed };
        let pixmap = crate::composite::render_page(&p, &opts, &self.generated.effects);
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
    pub fn rgb(&self, page: usize, dpi: f32, drop: Option<&dyn Fn(&typst::text::TextItem) -> bool>) -> Option<(u32, u32, Vec<u8>)> {
        let mut p = self.materialized_page(page)?;
        if let Some(drop) = drop {
            p.frame = without_text(&p.frame, drop);
        }
        let opts = typst_render::RenderOptions { pixel_per_pt: typst::utils::Scalar::new((dpi / 72.0).into()), render_bleed: false };
        let pixmap = crate::composite::render_page(&p, &opts, &self.generated.effects);
        let (w, h) = (pixmap.width(), pixmap.height());
        let mut rgb = Vec::with_capacity(w as usize * h as usize * 3);
        for px in pixmap.data().as_chunks::<4>().0 {
            // Premultiplied: over white, each channel gains what the alpha leaves.
            let paper = 255 - px[3];
            rgb.extend_from_slice(&[px[0].saturating_add(paper), px[1].saturating_add(paper), px[2].saturating_add(paper)]);
        }
        Some((w, h, rgb))
    }

    /// A page rendered over white paper directly as JPEG bytes `(width, height, jpeg)`.
    /// Uses 2× supersampling below 200 dpi when `supersample` is true.
    pub fn jpeg(&self, page: usize, dpi: f32, bleed: bool, quality: u8, supersample: bool) -> Option<(u32, u32, Vec<u8>)> {
        let p = self.materialized_page(page)?;
        let factor = if supersample && dpi < 200.0 { 2.0 } else { 1.0 };
        let opts = typst_render::RenderOptions {
            pixel_per_pt: typst::utils::Scalar::new((dpi * factor / 72.0).into()),
            render_bleed: bleed,
        };
        let rendered = crate::composite::render_page(&p, &opts, &self.generated.effects);
        let pixmap = if factor == 1.0 { rendered } else { halve(&rendered)? };
        let (w, h) = (pixmap.width(), pixmap.height());
        let mut rgb = Vec::with_capacity(w as usize * h as usize * 3);
        for px in pixmap.data().as_chunks::<4>().0 {
            let paper = 255 - px[3];
            rgb.extend_from_slice(&[
                px[0].saturating_add(paper),
                px[1].saturating_add(paper),
                px[2].saturating_add(paper),
            ]);
        }
        let img = image::RgbImage::from_raw(w, h, rgb)?;
        let mut out = Vec::new();
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100));
        img.write_with_encoder(enc).ok()?;
        Some((w, h, out))
    }

    /// Fraction of pixels on `page` darker than 245/255 when rendered over white paper.
    pub fn ink_fraction(&self, page: usize, dpi: f32, bleed: bool) -> Option<f64> {
        let p = self.materialized_page(page)?;
        let opts = typst_render::RenderOptions {
            pixel_per_pt: typst::utils::Scalar::new((dpi / 72.0).into()),
            render_bleed: bleed,
        };
        let pixmap = crate::composite::render_page(&p, &opts, &self.generated.effects);
        let count = (pixmap.width() as usize) * (pixmap.height() as usize);
        if count == 0 {
            return Some(0.0);
        }
        let mut ink: usize = 0;
        for px in pixmap.data().as_chunks::<4>().0 {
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
    /// Pages with substantial text or images in the layout report are skipped without rasterizing;
    /// remaining candidate pages are rasterized in parallel on native targets.
    pub fn blank_pages(&self, dpi: f32, threshold: f64) -> Vec<usize> {
        use std::collections::HashSet;
        let report = crate::inspect::report(self);
        let mut non_blank = HashSet::new();
        for page in &report {
            let area = page.width * page.height;
            let has_content = page.nodes.iter().any(|n| {
                if n.kind == "image" || n.kind == "svg" {
                    return true;
                }
                if matches!(n.kind, "p" | "h" | "text") {
                    let na = (n.rect.x1 - n.rect.x0).max(0.0) * (n.rect.y1 - n.rect.y0).max(0.0);
                    return na >= 0.01 * area;
                }
                false
            });
            if has_content {
                non_blank.insert(page.page);
            }
        }
        let candidates: Vec<usize> = (1..=self.page_count())
            .filter(|p| !non_blank.contains(p))
            .collect();
        #[cfg(not(target_arch = "wasm32"))]
        let mut blanks: Vec<usize> = {
            use rayon::prelude::*;
            candidates
                .into_par_iter()
                .filter(|&p| self.ink_fraction(p, dpi, true).is_some_and(|f| f < threshold))
                .collect()
        };
        #[cfg(target_arch = "wasm32")]
        let mut blanks: Vec<usize> = candidates
            .into_iter()
            .filter(|&p| self.ink_fraction(p, dpi, true).is_some_and(|f| f < threshold))
            .collect();
        blanks.sort_unstable();
        blanks
    }
}

/// A frame with the text runs `drop` picks left out, groups and all else kept.
fn without_text(frame: &typst::layout::Frame, drop: &dyn Fn(&typst::text::TextItem) -> bool) -> typst::layout::Frame {
    use typst::layout::FrameItem;
    let mut out = typst::layout::Frame::new(frame.size(), frame.kind());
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

/// Halves a pixmap, each pixel the mean of four (premultiplied, so edges blend right).
fn halve(src: &tiny_skia::Pixmap) -> Option<tiny_skia::Pixmap> {
    let (w, h) = (src.width() / 2, src.height() / 2);
    let mut out = tiny_skia::Pixmap::new(w.max(1), h.max(1))?;
    let sw = src.width() as usize;
    let s = src.data();
    let d = out.data_mut();
    for y in 0..h as usize {
        for x in 0..w as usize {
            for c in 0..4 {
                let at = |xx: usize, yy: usize| s[(yy * sw + xx) * 4 + c] as u32;
                let sum = at(2 * x, 2 * y) + at(2 * x + 1, 2 * y) + at(2 * x, 2 * y + 1) + at(2 * x + 1, 2 * y + 1);
                d[(y * w as usize + x) * 4 + c] = ((sum + 2) / 4) as u8;
            }
        }
    }
    Some(out)
}

/// Clears Typst's global memoization cache and Matenadar's static image/check
/// caches immediately (useful before opening a new document in 32-bit WebAssembly).
pub fn evict_cache() {
    comemo::evict(0);
    crate::lazy_images::clear_caches();
    crate::resample::clear_cache();
    crate::generate::clear_caches();
    crate::check::clear_cache();
}

pub(crate) fn compile(world: &MtWorld) -> Result<(PagedDocument, Vec<String>), EngineError> {
    let warned = typst::compile::<PagedDocument>(world);
    // Typst memoizes the layout and keeps every result until told to forget:
    // without this, each edit's layouts stay for good (half a megabyte a
    // keystroke on a short book, and WebAssembly memory never shrinks).
    // On 32-bit WebAssembly keep only the latest compile warm (`evict(1)`) so
    // back-to-back opens or wide edits never double peak linear memory.
    #[cfg(target_arch = "wasm32")]
    comemo::evict(1);
    #[cfg(not(target_arch = "wasm32"))]
    comemo::evict(10);
    let warnings = warned
        .warnings
        .iter()
        .map(|w| w.message.to_string())
        .filter(|m| !m.contains("layout did not converge") || true)
        .collect();
    warned.output.map(|d| (d, warnings)).map_err(diagnostics)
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

/// Traverses a Typst CST in O(N) once to build a `Span -> SpanLoc` index.
fn walk_syntax_spans(file: FileId, node: &SyntaxNode, offset: usize, out: &mut HashMap<Span, SpanLoc>) {
    let span = node.span();
    if !span.is_detached() {
        out.insert(span, SpanLoc { file, offset, len: node.len(), is_text: node.kind() == SyntaxKind::Text });
    }
    let mut pos = offset;
    for child in node.children() {
        walk_syntax_spans(file, child, pos, out);
        pos += child.len();
    }
}

#[allow(clippy::too_many_arguments)]
fn locate_in_frame(
    frame: &Frame,
    ts: Transform,
    x_pt: f64,
    y_pt: f64,
    spans: &HashMap<Span, SpanLoc>,
    generated: &Generated,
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
                locate_in_frame(&g.frame, ts2, x_pt, y_pt, spans, generated, best_text, best_other);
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
                    if let Some(loc) = spans.get(&glyph.span.0)
                        && let Some(map) = generated.map_for(loc.file)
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
                    && let Some(loc) = spans.get(span)
                    && let Some(map) = generated.map_for(loc.file)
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
                    && let Some(loc) = spans.get(span)
                    && let Some(map) = generated.map_for(loc.file)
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
fn page_prints(doc: &PagedDocument, known: &Prints) -> (Vec<u128>, Prints) {
    let mut next = Prints::with_capacity(known.len());
    let pages = doc.pages().iter().map(|p| frame_print(&p.frame, known, &mut next)).collect();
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
