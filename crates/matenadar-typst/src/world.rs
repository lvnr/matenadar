use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use typst::diag::{FileError, FileResult};
use typst::foundations::{Bytes, Datetime, Duration};
use typst::syntax::{FileId, RootedPath, Source, VirtualPath, VirtualRoot};
use typst::text::{Font, FontBook};
use typst::utils::LazyHash;
use typst::{Library, LibraryExt, World};
use typst_kit::fonts::FontStore;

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
                store.extend(typst_kit::fonts::scan(dir));
            }
            if system {
                store.extend(typst_kit::fonts::system());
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
        let mut store = FontStore::new();
        for data in files {
            for font in Font::iter(data) {
                let info = font.info().clone();
                store.push((font, info));
            }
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
        use typst::text::{FontStretch, FontStyle, FontVariant, FontWeight};
        let variant = FontVariant::new(
            if italic { FontStyle::Italic } else { FontStyle::Normal },
            FontWeight::from_number(weight),
            FontStretch::NORMAL,
        );
        let id = self.book().select(&family.to_lowercase(), variant)?;
        self.font(id)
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

/// Files made by the compiler (drawings, codes, lettering), served under `/@mt/`.
#[derive(Clone, Default)]
pub struct Virtual(Arc<Mutex<HashMap<String, Bytes>>>);

impl Virtual {
    pub fn insert(&self, name: &str, data: Vec<u8>) -> String {
        let path = format!("/@mt/{name}");
        self.0.lock().expect("virtual files").insert(path.clone(), Bytes::new(data));
        path
    }

    pub fn get(&self, path: &str) -> Option<Bytes> {
        self.0.lock().expect("virtual files").get(path).cloned()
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

/// The document's own files (pictures, drawings): given in memory, mapped to
/// disk paths, or read from under the asset root. In the browser there is no
/// file system, so every file is given in memory.
#[derive(Clone, Default)]
pub struct Files {
    root: Option<PathBuf>,
    /// Given files by path under the root, with a hash of their contents.
    given: Arc<Mutex<HashMap<String, (Bytes, u128)>>>,
    /// Virtual paths mapped directly to files on disk (read lazily on demand).
    mapped: Arc<Mutex<HashMap<String, PathBuf>>>,
}

impl Files {
    /// Files under `root`, plus any given later.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: Some(root.into()), given: Default::default(), mapped: Default::default() }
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

    /// Maps (or replaces) a virtual asset `path` directly to a file on disk,
    /// avoiding copying its bytes through IPC or memory until needed.
    pub fn give_path(&self, path: &str, disk_path: impl Into<PathBuf>) {
        let key = clean(path).to_string();
        self.given.lock().expect("files").remove(&key);
        self.mapped.lock().expect("mapped files").insert(key, disk_path.into());
    }

    /// Clears all in-memory and mapped files (keeps `root`).
    pub fn clear(&self) {
        self.given.lock().expect("files").clear();
        self.mapped.lock().expect("mapped files").clear();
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
            return fs::read(disk_path).ok().map(Bytes::new);
        }
        fs::read(self.root.as_ref()?.join(rel)).ok().map(Bytes::new)
    }

    pub fn exists(&self, path: &str) -> bool {
        let rel = clean(path);
        self.given.lock().expect("files").contains_key(rel)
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
        let modified = fs::metadata(self.root.as_ref()?.join(rel)).and_then(|m| m.modified()).ok()?;
        modified.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_nanos())
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }
}

fn clean(path: &str) -> &str {
    path.trim_start_matches('/')
}

/// The Typst world for one generated document: its source, fonts, the
/// document's files and the compiler's own files. No packages, no network,
/// nothing outside the root.
pub struct MtWorld {
    library: LazyHash<Library>,
    fonts: Arc<Fonts>,
    main: Source,
    files: Files,
    virt: Virtual,
}

impl MtWorld {
    pub fn new(source: String, files: Files, fonts: Arc<Fonts>, virt: Virtual) -> Self {
        let id = RootedPath::new(VirtualRoot::Project, VirtualPath::new("main.typ").expect("valid path")).intern();
        Self { library: LazyHash::new(Library::default()), fonts, main: Source::new(id, source), files, virt }
    }

    /// Replaces the source. Typst reparses only the changed range.
    pub fn set_source(&mut self, text: &str) {
        self.main.replace(text);
    }

    pub fn main_source(&self) -> &Source {
        &self.main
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
        &self.library
    }

    fn book(&self) -> &LazyHash<FontBook> {
        self.fonts.book()
    }

    fn main(&self) -> FileId {
        self.main.id()
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        if id == self.main.id() { Ok(self.main.clone()) } else { Err(FileError::AccessDenied) }
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        if !matches!(id.root(), VirtualRoot::Project) {
            return Err(FileError::AccessDenied);
        }
        let vpath = id.vpath().get_with_slash();
        if vpath.starts_with("/@mt/") {
            return self.virt.get(vpath).ok_or_else(|| FileError::NotFound(PathBuf::from(vpath)));
        }
        self.files.read(vpath).ok_or_else(|| FileError::NotFound(PathBuf::from(vpath)))
    }

    fn font(&self, index: usize) -> Option<Font> {
        self.fonts.font(index)
    }

    fn today(&self, _offset: Option<Duration>) -> Option<Datetime> {
        None
    }
}

impl typst_ide::IdeWorld for MtWorld {
    fn upcast(&self) -> &dyn World {
        self
    }
}
