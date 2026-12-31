use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read as _;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use typst::diag::{FileError, FileResult};
use typst::foundations::{Bytes, Datetime, Duration};
use typst::syntax::{FileId, RootedPath, Source, Span, SyntaxKind, SyntaxNode, VirtualPath, VirtualRoot};
use typst::text::{Font, FontBook};
use typst::utils::LazyHash;
use typst::{Library, LibraryExt, World};
use typst_kit::fonts::FontStore;

use crate::generate::Program;
use crate::glyphs::ImageInfo;
use crate::session::SpanLoc;

/// Fonts: the document's own folders first, then the system's, then Typst's
/// bundled faces. Scanning is the slow part of starting, so a set of fonts
/// is built once and shared.
pub struct Fonts {
    store: FontStore,
    /// Families asked for by another of their names, and the name Typst knows them by.
    aliases: Mutex<HashMap<String, Option<String>>>,
}

impl Fonts {
    /// Fonts found in folders and, if `system`, the system's. In WebAssembly
    /// there are no folders to scan: use [`Fonts::from_data`].
    pub fn new(font_dirs: &[PathBuf], system: bool) -> Self {
        #[allow(unused_mut)]
        let mut store = FontStore::new();
        #[cfg(not(target_arch = "wasm32"))]
        {
            for dir in font_dirs {
                store.extend(crate::scan::folder(dir));
            }
            if system {
                store.extend(crate::scan::system());
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (font_dirs, system);
        Self::finish(store)
    }

    /// Fonts given as the contents of font files (each may hold several faces).
    pub fn from_data(files: impl IntoIterator<Item = Bytes>) -> Self {
        Self::from_data_with_embedded(files, true)
    }

    /// Fonts given as the contents of font files, choosing whether Typst's
    /// bundled fallback faces are included (`embedded = false` matches a
    /// WebAssembly build built without `embedded-fonts`).
    pub fn from_data_with_embedded(files: impl IntoIterator<Item = Bytes>, embedded: bool) -> Self {
        Self::from_faces(files.into_iter().flat_map(Font::iter), embedded)
    }

    /// Fonts already read, `embedded` as in [`Fonts::from_data_with_embedded`].
    pub fn from_faces(faces: impl IntoIterator<Item = Font>, embedded: bool) -> Self {
        let mut store = FontStore::new();
        for font in faces {
            let info = font.info().clone();
            store.push((font, info));
        }
        if embedded {
            Self::finish(store)
        } else {
            Self { store, aliases: Mutex::default() }
        }
    }

    /// Convenience wrapper accepting raw byte buffers (`Vec<u8>`).
    pub fn from_raw(files: impl IntoIterator<Item = Vec<u8>>, embedded: bool) -> Self {
        Self::from_data_with_embedded(files.into_iter().map(Bytes::new), embedded)
    }

    /// Counts how many font faces a file buffer contains (0 if invalid).
    pub fn count_faces(data: Vec<u8>) -> usize {
        Font::iter(Bytes::new(data)).count()
    }

    /// Counts how many font faces a shared `Bytes` buffer contains without cloning.
    pub fn count_faces_bytes(data: &Bytes) -> usize {
        Font::iter(data.clone()).count()
    }

    fn finish(#[allow(unused_mut)] mut store: FontStore) -> Self {
        #[cfg(feature = "embedded-fonts")]
        store.extend(typst_kit::fonts::embedded());
        Self { store, aliases: Mutex::default() }
    }

    pub fn book(&self) -> &LazyHash<FontBook> {
        self.store.book()
    }

    pub fn font(&self, index: usize) -> Option<Font> {
        self.store.font(index)
    }

    /// The font a family name and variant select, as Typst would.
    pub fn select(&self, family: &str, weight: u16, italic: bool) -> Option<Font> {
        self.find(family, weight, italic).map(|(_, font)| font)
    }

    /// [`Fonts::select`], with the font's number.
    pub(crate) fn find(&self, family: &str, weight: u16, italic: bool) -> Option<(usize, Font)> {
        use typst::text::{FontStretch, FontStyle, FontVariant, FontWeight};
        let variant = FontVariant::new(
            if italic { FontStyle::Italic } else { FontStyle::Normal },
            FontWeight::from_number(weight),
            FontStretch::NORMAL,
        );
        let id = self.book().select(&family.to_lowercase(), variant)?;
        Some((id, self.font(id)?))
    }

    /// Where a font came from: its file (and index in a collection), or
    /// `None` for one given as bytes or bundled with Typst.
    pub fn file_of(&self, font: &Font) -> Option<(PathBuf, u32)> {
        let book = self.book();
        let info = font.info();
        (0..).map_while(|i| book.info(i).map(|f| (i, f))).filter(|(_, f)| *f == info).find_map(|(i, _)| {
            let source: &dyn std::any::Any = self.store.source(i)?;
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(path) = source.downcast_ref::<typst_kit::fonts::FontPath>()
                && self.store.font(i).as_ref() == Some(font)
            {
                return Some((path.path.clone(), path.index));
            }
            let _ = source;
            None
        })
    }

    /// The family Typst knows by `family` when a font names it otherwise.
    ///
    /// Typst names a family by its legacy name (name ID 1), which some
    /// families shorten (Garamond Premier Pro's is "Garamond Premr Pro"),
    /// while designers, fontconfig and font menus use the typographic name
    /// (ID 16) or the WWS one. A family Typst doesn't know is looked for
    /// among the fonts whose family starts with the same four letters, by
    /// those names; of the families that carry it, the one with a regular
    /// upright face. `None` when Typst knows it already, or no font has it.
    pub fn resolve(&self, family: &str) -> Option<String> {
        let wanted = family.trim().to_lowercase();
        if wanted.is_empty() || self.book().contains_family(&wanted) {
            return None;
        }
        if let Some(known) = self.aliases.lock().expect("font aliases").get(&wanted) {
            return known.clone();
        }
        // Candidates share the name's first four letters, spaces aside.
        let compact = |s: &str| s.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect::<String>();
        let prefix: String = compact(&wanted).chars().take(4).collect();
        let book = self.book();
        // Every family whose faces carry the name; one family's faces may be split
        // over several legacy names (an optical size, a weight: "… Capt", "… Smbd"),
        // so the one with a regular upright face wins, then the shortest name.
        let mut families: Vec<String> = Vec::new();
        for (i, info) in (0..).map_while(|i| book.info(i).map(|f| (i, f))).filter(|(_, f)| compact(&f.family).starts_with(&prefix)) {
            if families.contains(&info.family) {
                continue;
            }
            let Some(font) = self.font(i) else { continue };
            let Ok(face) = ttf_parser::Face::parse(font.data(), font.index()) else { continue };
            let named = face.names().into_iter().filter(|n| {
                matches!(n.name_id, ttf_parser::name_id::TYPOGRAPHIC_FAMILY | ttf_parser::name_id::WWS_FAMILY | ttf_parser::name_id::FAMILY) && n.is_unicode()
            });
            if named.filter_map(|n| n.to_string()).any(|n| n.to_lowercase() == wanted) {
                families.push(info.family.clone());
            }
        }
        let regular = |family: &String| {
            use typst::text::{FontStyle, FontWeight};
            book.select_family(&family.to_lowercase())
                .filter_map(|i| book.info(i))
                .any(|f| f.variant.style == FontStyle::Normal && f.variant.weight == FontWeight::REGULAR)
        };
        families.sort_by_key(|f| (!regular(f), f.len()));
        let found = families.into_iter().next();
        self.aliases.lock().expect("font aliases").insert(wanted, found.clone());
        found
    }

    /// Every family name, sorted.
    pub fn families(&self) -> Vec<String> {
        let mut v: Vec<String> = self.book().families().map(|(name, _)| name.to_string()).collect();
        v.sort();
        v.dedup();
        v
    }
}

/// Files made by the compiler (drawings, codes, lettering, lazy image proxies), served under `/@mt/`.
#[derive(Clone, Default)]
pub struct Virtual(Arc<Mutex<HashMap<String, Bytes>>>);

impl Virtual {
    pub fn insert(&self, name: &str, data: Vec<u8>) -> String {
        let path = format!("/@mt/{name}");
        let mut map = self.0.lock().expect("virtual files");
        // Keep the existing Bytes (same Arc/LazyHash) when content is unchanged.
        if map.get(&path).is_some_and(|existing| existing.as_slice() == data.as_slice()) {
            return path;
        }
        map.insert(path.clone(), Bytes::new(data));
        path
    }

    /// Inserts `data` under a content-addressed `/@mt/v-<hash>.<ext>` path so
    /// edits never renumber other pages' virtual files.
    pub fn insert_hashed(&self, ext: &str, data: Vec<u8>) -> String {
        let path = virtual_name(ext, &data);
        self.insert_named(&path, Bytes::new(data));
        path
    }

    /// Inserts `data` under its `virtual_name`.
    pub(crate) fn insert_named(&self, path: &str, data: Bytes) {
        let mut map = self.0.lock().expect("virtual files");
        if !map.contains_key(path) {
            map.insert(path.to_string(), data);
        }
    }

    pub fn get(&self, path: &str) -> Option<Bytes> {
        self.0.lock().expect("virtual files").get(path).cloned()
    }

    pub fn retain_keys(&self, keep: &HashSet<String>) {
        self.0.lock().expect("virtual files").retain(|k, _| keep.contains(k));
    }

    pub fn clear(&self) {
        self.0.lock().expect("virtual files").clear();
    }

    /// Independent copy of all current virtual files (used when exporting with
    /// extra programmatic PDF attachments without mutating the live session).
    pub fn snapshot(&self) -> Self {
        let copy = self.0.lock().expect("virtual files").clone();
        Self(Arc::new(Mutex::new(copy)))
    }
}

/// The path of a file made here, from what is in it.
pub(crate) fn virtual_name(ext: &str, data: &[u8]) -> String {
    format!("/@mt/v-{:032x}.{ext}", typst::utils::hash128(data))
}

/// Dimension metadata for a raster asset whose bytes have not been loaded yet
/// (e.g. streaming illustrations in the browser).
#[derive(Clone, Copy, Debug)]
pub struct FileMeta {
    pub width: u32,
    pub height: u32,
    pub dpi: Option<f64>,
    pub hash: u128,
}

#[cfg(not(target_arch = "wasm32"))]
const DISK_CACHE_BYTES: usize = 256 << 20;

#[derive(Default)]
struct DiskCache {
    entries: Vec<((PathBuf, u128, u64), Bytes)>,
    total_bytes: usize,
}

/// The document's own files (pictures, drawings): given in memory, mapped to
/// disk paths, metadata-only placeholders, or read from under the asset root.
#[derive(Clone, Default)]
pub struct Files {
    root: Option<PathBuf>,
    /// Given files by path under the root, with a hash of their contents.
    given: Arc<Mutex<HashMap<String, (Bytes, u128)>>>,
    /// Virtual paths mapped directly to files on disk (read lazily on demand).
    mapped: Arc<Mutex<HashMap<String, PathBuf>>>,
    /// Pre-declared dimensions for raster assets whose bytes arrive later.
    meta: Arc<Mutex<HashMap<String, FileMeta>>>,
    /// Bounded LRU cache of `(disk_path, mtime_nanos, len) -> Bytes` so native
    /// `matenadar serve` doesn't re-read or re-SipHash images on every edit.
    disk_cache: Arc<Mutex<DiskCache>>,
    /// Cached parsed image headers keyed by `(path, version)`.
    header_cache: Arc<Mutex<HashMap<(String, u128), Option<ImageInfo>>>>,
}

impl Files {
    /// Files under `root`, plus any given later.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: Some(root.into()), ..Self::default() }
    }

    /// Only files that are given (in memory or mapped to disk paths).
    pub fn memory() -> Self {
        Self::default()
    }

    /// Gives (or replaces) the file at `path`, relative to the root.
    pub fn give(&self, path: &str, data: Vec<u8>) {
        let key = clean(path).to_string();
        let data = Bytes::new(data);
        let hash = typst::utils::hash128(&data);
        self.mapped.lock().expect("mapped files").remove(&key);
        self.given.lock().expect("files").insert(key, (data, hash));
    }

    /// Registers image dimensions for `path` without requiring its bytes yet.
    /// Once `give(path, data)` supplies the bytes, rendering materializes the real image.
    pub fn give_meta(&self, path: &str, width: u32, height: u32, dpi: Option<f64>, hash: u128) {
        if width == 0 || height == 0 {
            return;
        }
        let key = clean(path).to_string();
        self.meta.lock().expect("file meta").insert(key, FileMeta { width, height, dpi, hash });
    }

    /// Convenience wrapper accepting an optional caller-supplied hash string.
    pub fn give_meta_hashed(&self, path: &str, width: u32, height: u32, dpi: Option<f64>, hash: Option<&str>) {
        let h = hash
            .map(|s| typst::utils::hash128(s.as_bytes()))
            .unwrap_or_else(|| typst::utils::hash128(&(path, width, height)));
        self.give_meta(path, width, height, dpi, h);
    }

    pub fn meta(&self, path: &str) -> Option<FileMeta> {
        let rel = clean(path);
        self.meta.lock().expect("file meta").get(rel).copied()
    }

    /// Maps (or replaces) a virtual asset `path` directly to a file on disk,
    /// avoiding copying its bytes through IPC or memory until needed.
    pub fn give_path(&self, path: &str, disk_path: impl Into<PathBuf>) {
        let key = clean(path).to_string();
        self.given.lock().expect("files").remove(&key);
        self.mapped.lock().expect("mapped files").insert(key, disk_path.into());
    }

    /// Clears all in-memory, metadata, cached, and mapped files (keeps `root`).
    pub fn clear(&self) {
        self.given.lock().expect("files").clear();
        self.mapped.lock().expect("mapped files").clear();
        self.meta.lock().expect("file meta").clear();
        if let Ok(mut dc) = self.disk_cache.lock() {
            dc.entries.clear();
            dc.entries.shrink_to_fit();
            dc.total_bytes = 0;
        }
        self.header_cache.lock().expect("header cache").clear();
    }

    fn read_disk_cached(&self, disk_path: &Path) -> Option<Bytes> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let meta = fs::metadata(disk_path).ok()?;
            let mtime = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
            let len = meta.len();
            let key = (disk_path.to_path_buf(), mtime, len);
            if let Ok(mut cache) = self.disk_cache.lock()
                && let Some(pos) = cache.entries.iter().position(|(k, _)| *k == key)
            {
                let item = cache.entries.remove(pos);
                let out = item.1.clone();
                cache.entries.push(item);
                return Some(out);
            }
            let bytes = Bytes::new(fs::read(disk_path).ok()?);
            let blen = bytes.len();
            if blen <= DISK_CACHE_BYTES
                && let Ok(mut cache) = self.disk_cache.lock()
            {
                cache.total_bytes += blen;
                cache.entries.push((key, bytes.clone()));
                while cache.total_bytes > DISK_CACHE_BYTES && cache.entries.len() > 1 {
                    let evicted = cache.entries.remove(0);
                    cache.total_bytes = cache.total_bytes.saturating_sub(evicted.1.len());
                }
            }
            Some(bytes)
        }
        #[cfg(target_arch = "wasm32")]
        {
            fs::read(disk_path).ok().map(Bytes::new)
        }
    }

    pub fn read(&self, path: &str) -> Option<Bytes> {
        let rel = clean(path);
        if rel.split('/').any(|c| c == "..") {
            return None;
        }
        if let Some((data, _)) = self.given.lock().expect("files").get(rel) {
            return Some(data.clone());
        }
        if let Some(disk_path) = self.mapped.lock().expect("mapped files").get(rel).cloned() {
            return self.read_disk_cached(&disk_path);
        }
        let disk_path = self.root.as_ref()?.join(rel);
        self.read_disk_cached(&disk_path)
    }

    /// Reads only header metadata `(width, height, dpi, format)` for a raster file
    /// without decoding pixels or even reading full multi-MB disk files when possible.
    pub fn header_info(&self, path: &str) -> Option<ImageInfo> {
        let rel = clean(path);
        if rel.split('/').any(|c| c == "..") {
            return None;
        }
        let ver = self.version(rel)?;
        let cache_key = (rel.to_string(), ver);
        if let Some(cached) = self.header_cache.lock().expect("header cache").get(&cache_key).copied() {
            return cached;
        }
        let info = if let Some((data, _)) = self.given.lock().expect("files").get(rel) {
            crate::glyphs::image_info(data)
        } else if let Some(disk_path) = self.mapped.lock().expect("mapped files").get(rel).cloned()
            .or_else(|| self.root.as_ref().map(|r| r.join(rel)))
        {
            read_header_info_from_disk(&disk_path).or_else(|| {
                // Fallback for JPEGs with >64KB APP/ICC headers before SOF.
                self.read_disk_cached(&disk_path).and_then(|b| crate::glyphs::image_info(&b))
            })
        } else if let Some(m) = self.meta.lock().expect("file meta").get(rel).copied() {
            Some(ImageInfo {
                width: m.width,
                height: m.height,
                dpi: m.dpi,
                format: typst::visualize::ExchangeFormat::Png,
            })
        } else {
            None
        };
        let mut hc = self.header_cache.lock().expect("header cache");
        if hc.len() > 4096 {
            hc.clear();
        }
        hc.insert(cache_key, info);
        info
    }

    pub fn exists(&self, path: &str) -> bool {
        let rel = clean(path);
        self.given.lock().expect("files").contains_key(rel)
            || self.meta.lock().expect("file meta").contains_key(rel)
            || self.mapped.lock().expect("mapped files").get(rel).is_some_and(|p| p.is_file())
            || self.root.as_ref().is_some_and(|r| r.join(rel).is_file())
    }

    /// A number that changes when the file does: a given file's hash, or a
    /// file's modification time (combined with its path hash for mapped files).
    pub fn version(&self, path: &str) -> Option<u128> {
        let rel = clean(path);
        if let Some((_, hash)) = self.given.lock().expect("files").get(rel) {
            return Some(*hash);
        }
        if let Some(disk_path) = self.mapped.lock().expect("mapped files").get(rel).cloned() {
            let meta = fs::metadata(&disk_path).ok()?;
            let mtime = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
            let path_hash = typst::utils::hash128(disk_path.to_string_lossy().as_bytes());
            return Some(mtime ^ path_hash ^ (meta.len() as u128));
        }
        if let Some(m) = self.meta.lock().expect("file meta").get(rel) {
            return Some(m.hash);
        }
        let modified = fs::metadata(self.root.as_ref()?.join(rel)).and_then(|m| m.modified()).ok()?;
        modified.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_nanos())
    }

    /// A number that changes with anything these methods say of `path`: the
    /// file's contents, what was declared of it, whether it is there.
    pub(crate) fn stamp(&self, path: &str) -> u128 {
        let rel = clean(path);
        if let Some((_, hash)) = self.given.lock().expect("files").get(rel) {
            return *hash;
        }
        let on_disk = |path: &Path| fs::metadata(path).ok().map(|m| (m.is_file(), m.len(), m.modified().ok()));
        let mapped = self.mapped.lock().expect("mapped files").get(rel).cloned();
        let declared = self.meta.lock().expect("file meta").get(rel).map(|m| (m.width, m.height, m.dpi.map(f64::to_bits), m.hash));
        let in_root = self.root.as_ref().map(|r| on_disk(&r.join(rel)));
        typst::utils::hash128(&(mapped.map(|p| (on_disk(&p), p)), declared, in_root))
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }
}

fn read_header_info_from_disk(disk_path: &Path) -> Option<ImageInfo> {
    let mut file = fs::File::open(disk_path).ok()?;
    let mut buf = vec![0u8; 65536];
    let mut total = 0;
    while total < buf.len() {
        let n = file.read(&mut buf[total..]).ok()?;
        if n == 0 {
            break;
        }
        total += n;
    }
    buf.truncate(total);
    crate::glyphs::image_info(&buf)
}

fn clean(path: &str) -> &str {
    path.trim_start_matches('/')
}

/// Interns a project-relative Typst `FileId` (e.g. `"main.typ"` or `"/@src/design.typ"`).
pub fn source_file_id(vpath: &str) -> FileId {
    RootedPath::new(
        VirtualRoot::Project,
        VirtualPath::new(vpath.trim_start_matches('/')).expect("valid virtual path"),
    )
    .intern()
}

/// The static `prelude.typ` `Source`, parsed once for the entire process.
fn prelude_source() -> Source {
    static PRELUDE_SRC: OnceLock<Source> = OnceLock::new();
    PRELUDE_SRC
        .get_or_init(|| Source::new(source_file_id("/@src/prelude.typ"), crate::generate::PRELUDE.to_string()))
        .clone()
}

/// Typst's standard library, made (and hashed) once for the entire process:
/// on a one-page document that takes as long as the layout.
pub(crate) fn library() -> &'static LazyHash<Library> {
    static LIBRARY: OnceLock<LazyHash<Library>> = OnceLock::new();
    LIBRARY.get_or_init(|| LazyHash::new(Library::default()))
}

/// Where the pieces of one source file's syntax are, by the number of their
/// span. Numbers grow through a file, so they are found by halving.
struct Spans(Vec<SpanAt>);

struct SpanAt {
    span: u64,
    offset: u32,
    /// The piece's length, doubled, and one more when it is text.
    len_text: u32,
}

impl Spans {
    fn of(source: &Source) -> Self {
        fn collect(node: &SyntaxNode, offset: usize, out: &mut Vec<SpanAt>) {
            let span = node.span();
            if !span.is_detached() {
                let len_text = (node.len() as u32) << 1 | (node.kind() == SyntaxKind::Text) as u32;
                out.push(SpanAt { span: span.into_raw().get(), offset: offset as u32, len_text });
            }
            let mut pos = offset;
            for child in node.children() {
                collect(child, pos, out);
                pos += child.len();
            }
        }
        let mut out = Vec::new();
        collect(source.root(), 0, &mut out);
        debug_assert!(out.is_sorted_by_key(|s| s.span), "span numbers grow through a file");
        out.shrink_to_fit();
        Self(out)
    }

    fn get(&self, file: FileId, span: Span) -> Option<SpanLoc> {
        let i = self.0.binary_search_by_key(&span.into_raw().get(), |s| s.span).ok()?;
        let at = &self.0[i];
        Some(SpanLoc { file, offset: at.offset as usize, len: (at.len_text >> 1) as usize, is_text: at.len_text & 1 == 1 })
    }
}

/// A source file of the program. Its spans are looked at when one is first
/// asked for, and again only after its text changes.
#[derive(Clone)]
struct SourceFile {
    source: Source,
    spans: OnceLock<Arc<Spans>>,
}

impl SourceFile {
    fn new(source: Source) -> Self {
        Self { source, spans: OnceLock::new() }
    }

    /// Replaces the text. Typst reparses only the changed range. Says whether
    /// there is one.
    fn replace(&mut self, text: &str) -> bool {
        let Some((was, now)) = difference(self.source.text(), text) else { return false };
        let parsed = self.source.edit(was, &text[now]);
        debug_assert_eq!(self.source.text(), text);
        // Where many edits left no numbers for the spans of new pieces, Typst
        // can leave them without any.
        if !numbered(self.source.root(), 0, &parsed) {
            self.source = Source::new(self.source.id(), text.to_string());
        }
        self.spans = OnceLock::new();
        true
    }
}

/// Whether every piece of the syntax in some range has a span.
fn numbered(node: &SyntaxNode, offset: usize, within: &Range<usize>) -> bool {
    if node.span().is_detached() {
        return false;
    }
    let mut pos = offset;
    node.children().all(|child| {
        let start = pos;
        pos += child.len();
        pos < within.start || start > within.end || numbered(child, start, within)
    })
}

/// The change between two program's source files.
pub(crate) enum Followed {
    /// Every file says what it said.
    Same,
    /// One file differs.
    One(FileId),
    /// Several do, or they are other files.
    Many,
}

/// The smallest ranges of whole characters in which two texts differ.
///
/// (Typst's `Source::replace` finds them too, but takes a character more
/// for the same when only the last bytes of two characters match, as in
/// "é" and "ĩ", and leaves the old one standing.)
fn difference(old: &str, new: &str) -> Option<(Range<usize>, Range<usize>)> {
    const STEP: usize = 64;
    let (a, b) = (old.as_bytes(), new.as_bytes());
    if a == b {
        return None;
    }
    // Long stretches that are the same are skipped a step at a time.
    let shared = a.len().min(b.len());
    let mut start = 0;
    while start + STEP <= shared && a[start..start + STEP] == b[start..start + STEP] {
        start += STEP;
    }
    while start < shared && a[start] == b[start] {
        start += 1;
    }
    while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
        start -= 1;
    }
    let left = shared - start;
    let mut end = 0;
    while end + STEP <= left && a[a.len() - end - STEP..a.len() - end] == b[b.len() - end - STEP..b.len() - end] {
        end += STEP;
    }
    while end < left && a[a.len() - end - 1] == b[b.len() - end - 1] {
        end += 1;
    }
    while !old.is_char_boundary(a.len() - end) || !new.is_char_boundary(b.len() - end) {
        end -= 1;
    }
    Some((start..a.len() - end, start..b.len() - end))
}

/// The source files of an [`MtWorld`] at one time, for [`MtWorld::restore`].
pub(crate) struct SourceSnapshot(HashMap<FileId, SourceFile>);

impl SourceSnapshot {
    pub fn source(&self, id: FileId) -> Option<&Source> {
        self.0.get(&id).map(|f| &f.source)
    }
}

/// The Typst world for one generated document: its source files (split by item
/// so `comemo` caches untouched sections/pages independently), fonts, the
/// document's files and the compiler's own files. No packages, no network,
/// nothing outside the root.
pub struct MtWorld {
    fonts: Arc<Fonts>,
    main_id: FileId,
    prelude_id: FileId,
    sources: HashMap<FileId, SourceFile>,
    files: Files,
    virt: Virtual,
    read: Mutex<FilesRead>,
}

/// The document's files Typst has read, with what each was at the time.
pub(crate) type FilesRead = HashMap<String, u128>;

impl MtWorld {
    pub fn new(source: String, files: Files, fonts: Arc<Fonts>, virt: Virtual) -> Self {
        Self::from_sources(source, [], files, fonts, virt)
    }

    /// Creates a multi-file world (`main.typ` + `/@src/prelude.typ` + extra `/@src/*.typ` files).
    pub fn from_sources(
        main_text: String,
        extra: impl IntoIterator<Item = (FileId, String)>,
        files: Files,
        fonts: Arc<Fonts>,
        virt: Virtual,
    ) -> Self {
        let main_id = source_file_id("main.typ");
        let prelude = prelude_source();
        let prelude_id = prelude.id();
        let mut sources = HashMap::new();
        sources.insert(prelude_id, SourceFile::new(prelude));
        sources.insert(main_id, SourceFile::new(Source::new(main_id, main_text)));
        for (id, text) in extra {
            sources.insert(id, SourceFile::new(Source::new(id, text)));
        }
        Self { fonts, main_id, prelude_id, sources, files, virt, read: Mutex::default() }
    }

    /// Replaces `main.typ` only. Typst reparses only the changed range.
    pub fn set_source(&mut self, text: &str) {
        self.replace(self.main_id, text);
    }

    fn replace(&mut self, id: FileId, text: &str) -> bool {
        self.sources.get_mut(&id).expect("a file of the program").replace(text)
    }

    /// This world with another `main.typ` and other files of the compiler's own.
    ///
    /// What the two texts share keeps its spans, so Typst knows it again: in a
    /// world made afresh one more statement would give every other a new span,
    /// and the whole document a new layout.
    pub(crate) fn with_main(&self, text: &str, virt: Virtual) -> Self {
        let mut world = Self {
            fonts: self.fonts.clone(),
            main_id: self.main_id,
            prelude_id: self.prelude_id,
            sources: self.sources.clone(),
            files: self.files.clone(),
            virt,
            read: Mutex::default(),
        };
        world.set_source(text);
        world
    }

    /// Incrementally updates `main.typ` and extra `/@src/*.typ` files, leaving
    /// unchanged files completely untouched so Typst `comemo` reuses their `eval`
    /// and page layouts with zero reparsing.
    pub fn update_sources<S: AsRef<str>>(&mut self, main_text: &str, extra: impl IntoIterator<Item = (FileId, S)>) {
        let mut keep = HashSet::from([self.main_id, self.prelude_id]);
        self.set_source(main_text);
        for (id, text) in extra {
            let text = text.as_ref();
            keep.insert(id);
            self.sources
                .entry(id)
                .and_modify(|file| {
                    file.replace(text);
                })
                .or_insert_with(|| SourceFile::new(Source::new(id, text.to_string())));
        }
        self.sources.retain(|id, _| keep.contains(id));
    }

    /// Goes on from the program `last`, whose source files these are, to
    /// `next`: only the files that differ are looked at.
    pub(crate) fn follow(&mut self, last: &Program, next: &Program) -> Followed {
        let Some(sources) = next.new_sources(last) else {
            self.update_sources(&next.main, next.sources());
            return Followed::Many;
        };
        let sources = std::iter::once((self.main_id, next.main.as_str())).chain(sources);
        let mut followed = Followed::Same;
        for (id, text) in sources {
            if self.replace(id, text) {
                followed = if matches!(followed, Followed::Same) { Followed::One(id) } else { Followed::Many };
            }
        }
        followed
    }

    /// The source files as they are, to go back to (they share their contents).
    pub(crate) fn snapshot(&self) -> SourceSnapshot {
        SourceSnapshot(self.sources.clone())
    }

    /// Goes back to the source files of a snapshot: the very ones, so that
    /// the spans of a layout made from them still name their syntax.
    pub(crate) fn restore(&mut self, snapshot: SourceSnapshot) {
        self.sources = snapshot.0;
    }

    /// Puts other files down as those read (none, when a layout of all of it
    /// is next), and gives those there were.
    pub(crate) fn note_read(&self, files: FilesRead) -> FilesRead {
        std::mem::replace(&mut self.read.lock().expect("files read"), files)
    }

    /// Whether every file Typst has read since is still what it was then.
    pub(crate) fn read_same(&self) -> bool {
        self.read.lock().expect("files read").iter().all(|(path, &stamp)| self.files.stamp(path) == stamp)
    }

    /// The file of the definitions every other file starts with.
    pub(crate) fn prelude(&self) -> FileId {
        self.prelude_id
    }

    pub fn main_source(&self) -> &Source {
        self.source_by_id(self.main_id).expect("main source")
    }

    pub fn source_by_id(&self, id: FileId) -> Option<&Source> {
        self.sources.get(&id).map(|f| &f.source)
    }

    pub fn all_sources(&self) -> impl Iterator<Item = &Source> {
        self.sources.values().map(|f| &f.source)
    }

    /// Where a span of the generated program is. None for the prelude's: it
    /// belongs to no node.
    pub(crate) fn locate_span(&self, span: Span) -> Option<SpanLoc> {
        let id = span.id().filter(|id| *id != self.prelude_id)?;
        let file = self.sources.get(&id)?;
        file.spans.get_or_init(|| Arc::new(Spans::of(&file.source))).get(id, span)
    }

    pub fn files(&self) -> &Files {
        &self.files
    }

    pub fn fonts(&self) -> &Arc<Fonts> {
        &self.fonts
    }
}

impl World for MtWorld {
    fn library(&self) -> &LazyHash<Library> {
        library()
    }

    fn book(&self) -> &LazyHash<FontBook> {
        self.fonts.book()
    }

    fn main(&self) -> FileId {
        self.main_id
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        self.source_by_id(id).cloned().ok_or(FileError::AccessDenied)
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        if !matches!(id.root(), VirtualRoot::Project) {
            return Err(FileError::AccessDenied);
        }
        let vpath = id.vpath().get_with_slash();
        if vpath.starts_with("/@mt/") {
            return self.virt.get(vpath).ok_or_else(|| FileError::NotFound(PathBuf::from(vpath)));
        }
        // Noted before it is read, so that a change just after is seen as one.
        let stamp = self.files.stamp(vpath);
        self.read.lock().expect("files read").insert(vpath.to_string(), stamp);
        self.files.read(vpath).ok_or_else(|| FileError::NotFound(PathBuf::from(vpath)))
    }

    fn font(&self, index: usize) -> Option<Font> {
        self.fonts.font(index)
    }

    fn today(&self, _offset: Option<Duration>) -> Option<Datetime> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn whole(source: &Source) -> bool {
        numbered(source.root(), 0, &(0..source.text().len()))
    }

    /// Pieces put in between others in ever smaller gaps leave no numbers
    /// for new ones, and an edit there that keeps their count and length
    /// makes Typst keep pieces without spans.
    #[test]
    fn every_piece_keeps_a_span() {
        let id = source_file_id("/@src/nested.typ");
        let mut bare = Source::new(id, "#f[ab]".to_string());
        let mut file = SourceFile::new(bare.clone());
        let mut lost = false;
        for depth in 0..40 {
            let text = file.source.text().replace(if depth % 2 == 0 { "ab" } else { "cd" }, "#f[ab]#g[x]");
            for text in [text.replace("ab", "ef"), text.replace("ab", "cd"), text.replace("ab", if depth % 2 == 0 { "cd" } else { "ab" })] {
                file.replace(&text);
                assert_eq!(file.source.text(), text);
                assert!(whole(&file.source), "{text}");
                if let Some((was, now)) = difference(bare.text(), &text) {
                    bare.edit(was, &text[now]);
                    lost |= !whole(&bare);
                }
            }
        }
        assert!(lost, "Typst alone keeps them all: nothing was tried here");
    }

    #[test]
    fn differences_are_of_whole_characters() {
        for (old, new) in [("aéb", "aĩb"), ("é", "ĩ"), ("", "x"), ("abab", "ab"), ("日本", "日木"), ("same", "same")] {
            match difference(old, new) {
                None => assert_eq!(old, new),
                Some((was, now)) => {
                    let mut text = old.to_string();
                    text.replace_range(was, &new[now]);
                    assert_eq!(text, new);
                }
            }
        }
    }
}
