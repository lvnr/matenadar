//! `matenadar serve`: a persistent typesetting server driven by JSON lines on
//! stdin. Each request is `{"id": …, "method": …, "params": {…}}` and gets
//! `{"id": …, "result": …}` or `{"id": …, "error": "…"}` on stdout.
//!
//! Keeps loaded fonts warm across documents, maps document assets directly to
//! disk paths without copying bytes through IPC, caches recent read-only
//! layouts by caller-supplied `cache_key`, and exposes full parity with the
//! WebAssembly engine plus native multi-core rendering and direct file I/O.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, anyhow};
use matenadar_model::{Document, Op};
use matenadar_typst::{
    Bytes, CheckOptions, Editor, Files, Fonts, Paths, PdfAttachmentData, PdfOptions, Session, check,
    inspect,
};
use rayon::prelude::*;
use serde_json::{Value, json};

const DEFAULT_CACHE_MAX: usize = 4;

enum Active {
    None,
    Owned(Editor),
    Cached(String),
}

struct State {
    /// Raw font buffers loaded via `add_font`, deduplicated by key (path or content hash).
    font_buffers: Vec<Bytes>,
    font_seen: HashMap<String, usize>,
    /// Cached compiled font sets keyed by `embedded_fonts`.
    built_fonts: HashMap<bool, Arc<Fonts>>,
    /// Cached default system font set so `open()` never rescans OS fonts repeatedly.
    system_fonts: Option<Arc<Fonts>>,
    /// Files supplied via `add_file` / `add_file_path` / `add_files`.
    files: Files,
    /// Currently active document editor.
    active: Active,
    /// LRU cache of read-only laid-out editors keyed by caller-supplied `cache_key`.
    cache: HashMap<String, Editor>,
    cache_order: VecDeque<String>,
    cache_max: usize,
}

impl State {
    fn new() -> Self {
        let cache_max = std::env::var("MATENADAR_SERVE_CACHE_MAX")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(DEFAULT_CACHE_MAX);
        Self {
            font_buffers: Vec::new(),
            font_seen: HashMap::new(),
            built_fonts: HashMap::new(),
            system_fonts: None,
            files: Files::memory(),
            active: Active::None,
            cache: HashMap::new(),
            cache_order: VecDeque::new(),
            cache_max,
        }
    }

    fn get_or_build_fonts(&mut self, embedded: bool) -> Arc<Fonts> {
        if let Some(f) = self.built_fonts.get(&embedded) {
            return f.clone();
        }
        let built = Arc::new(Fonts::from_data_with_embedded(self.font_buffers.iter().cloned(), embedded));
        self.built_fonts.insert(embedded, built.clone());
        built
    }

    fn get_system_fonts(&mut self) -> Arc<Fonts> {
        self.system_fonts
            .get_or_insert_with(|| Arc::new(Fonts::new(&[], true)))
            .clone()
    }

    fn add_font_bytes(&mut self, key: String, data: Vec<u8>) -> Result<(usize, bool)> {
        if let Some(&faces) = self.font_seen.get(&key) {
            return Ok((faces, true));
        }
        let bytes = Bytes::new(data);
        let faces = Fonts::count_faces_bytes(&bytes);
        if faces == 0 {
            return Err(anyhow!("not a font file"));
        }
        self.font_buffers.push(bytes);
        self.font_seen.insert(key, faces);
        self.built_fonts.clear();
        Ok((faces, false))
    }

    fn editor_ref(&self) -> Result<&Editor> {
        match &self.active {
            Active::Owned(e) => Ok(e),
            Active::Cached(k) => self.cache.get(k).ok_or_else(|| anyhow!("open a document first")),
            Active::None => Err(anyhow!("open a document first")),
        }
    }

    /// Returns a mutable reference to the active editor, detaching from the
    /// read-only LRU cache first so mutations never corrupt cached layouts.
    fn editor_mut_for_edit(&mut self) -> Result<&mut Editor> {
        if matches!(&self.active, Active::Cached(_))
            && let Active::Cached(key) = std::mem::replace(&mut self.active, Active::None)
        {
            self.cache_order.retain(|k| k != &key);
            if let Some(ed) = self.cache.remove(&key) {
                self.active = Active::Owned(ed);
            }
        }
        match &mut self.active {
            Active::Owned(e) => Ok(e),
            _ => Err(anyhow!("open a document first")),
        }
    }

    fn touch_cache(&mut self, key: &str) {
        self.cache_order.retain(|k| k != key);
        self.cache_order.push_back(key.to_string());
    }

    fn insert_cache(&mut self, key: String, editor: Editor) {
        if self.cache_max == 0 {
            self.active = Active::Owned(editor);
            return;
        }
        self.cache_order.retain(|k| k != &key);
        self.cache.insert(key.clone(), editor);
        self.cache_order.push_back(key.clone());
        while self.cache.len() > self.cache_max {
            if let Some(oldest) = self.cache_order.pop_front() {
                if oldest == key {
                    self.cache_order.push_back(oldest);
                    break;
                }
                self.cache.remove(&oldest);
            } else {
                break;
            }
        }
        self.active = Active::Cached(key);
    }
}

pub fn serve() -> Result<()> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let reader = BufReader::with_capacity(256 * 1024, stdin.lock());
    let mut writer = BufWriter::with_capacity(64 * 1024, stdout.lock());
    let mut state = State::new();
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                writeln!(writer, "{}", json!({"id": null, "error": format!("not JSON: {e}")}))?;
                writer.flush()?;
                continue;
            }
        };
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
        let reply = match handle(&mut state, method, &params) {
            Ok(result) => json!({"id": id, "result": result}),
            Err(e) => json!({"id": id, "error": format!("{e:#}")}),
        };
        writeln!(writer, "{reply}")?;
        writer.flush()?;
        if method == "quit" {
            break;
        }
    }
    Ok(())
}

fn handle(state: &mut State, method: &str, p: &Value) -> Result<Value> {
    let str_of = |k: &str| p.get(k).and_then(Value::as_str);
    let num_of = |k: &str| p.get(k).and_then(Value::as_f64).ok_or_else(|| anyhow!("{method} needs {k}"));
    let id_of = || str_of("id").ok_or_else(|| anyhow!("{method} needs id"));

    match method {
        "quit" => return Ok(json!(true)),
        "ping" => return Ok(json!({"ok": true, "version": env!("CARGO_PKG_VERSION")})),
        "reset" => {
            state.active = Active::None;
            if p.get("clear_files").and_then(Value::as_bool).unwrap_or(true) {
                state.files = Files::memory();
            }
            if p.get("clear_fonts").and_then(Value::as_bool).unwrap_or(false) {
                state.font_buffers.clear();
                state.font_seen.clear();
                state.built_fonts.clear();
            }
            if p.get("clear_cache").and_then(Value::as_bool).unwrap_or(false) {
                state.cache.clear();
                state.cache_order.clear();
            }
            return Ok(json!(true));
        }
        "clear_files" => {
            state.files = Files::memory();
            return Ok(json!(true));
        }
        "clear_cache" => {
            if let Active::Cached(_) = state.active {
                state.active = Active::None;
            }
            state.cache.clear();
            state.cache_order.clear();
            return Ok(json!(true));
        }
        "add_font" => {
            let (key, data) = if let Some(path) = str_of("path") {
                if let Some(&faces) = state.font_seen.get(&format!("path:{path}")) {
                    return Ok(json!({"faces": faces, "cached": true}));
                }
                let data = std::fs::read(path).map_err(|e| anyhow!("reading font {path}: {e}"))?;
                (format!("path:{path}"), data)
            } else if let Some(b64) = str_of("data_base64") {
                let data = decode_base64(b64)?;
                let hash = fnv1a_128(&data);
                (format!("hash:{hash:032x}:{}", data.len()), data)
            } else {
                return Err(anyhow!("add_font needs path or data_base64"));
            };
            let (faces, cached) = state.add_font_bytes(key, data)?;
            return Ok(json!({"faces": faces, "cached": cached}));
        }
        "add_file" => {
            let vpath = str_of("path").ok_or_else(|| anyhow!("add_file needs path"))?;
            if vpath.split('/').any(|c| c == "..") {
                return Err(anyhow!("file paths may not leave the asset root: {vpath}"));
            }
            if let Some(disk_path) = str_of("file_path") {
                state.files.give_path(vpath, disk_path);
            } else if let Some(b64) = str_of("data_base64") {
                state.files.give(vpath, decode_base64(b64)?);
            } else {
                return Err(anyhow!("add_file needs file_path or data_base64"));
            }
            return Ok(json!(true));
        }
        "add_files" => {
            let map = p.get("paths").and_then(Value::as_object).ok_or_else(|| anyhow!("add_files needs paths object"))?;
            let mut count = 0usize;
            for (vpath, val) in map {
                if vpath.split('/').any(|c| c == "..") {
                    return Err(anyhow!("file paths may not leave the asset root: {vpath}"));
                }
                let disk_path = val.as_str().ok_or_else(|| anyhow!("add_files value for {vpath} must be a path string"))?;
                state.files.give_path(vpath, disk_path);
                count += 1;
            }
            return Ok(json!({"added": count}));
        }
        "add_file_meta" => {
            let vpath = str_of("path").ok_or_else(|| anyhow!("add_file_meta needs path"))?;
            if vpath.split('/').any(|c| c == "..") {
                return Err(anyhow!("file paths may not leave the asset root: {vpath}"));
            }
            let width = num_of("width")? as u32;
            let height = num_of("height")? as u32;
            let dpi = p.get("dpi").and_then(Value::as_f64);
            let hash = p.get("hash").and_then(Value::as_str);
            state.files.give_meta_hashed(vpath, width, height, dpi, hash);
            return Ok(json!(true));
        }
        "assets" => {
            let raw = match (p.get("doc"), str_of("path")) {
                (Some(d), _) => d.clone(),
                (None, Some(path)) => serde_json::from_str(&std::fs::read_to_string(path)?)?,
                _ => return Err(anyhow!("assets needs doc or path")),
            };
            let doc = Document::from_value(raw.clone()).map_err(|e| anyhow!(e))?;
            return Ok(json!({"fonts": doc.fonts, "files": Document::assets_in_value(&raw)}));
        }
        "fonts" => {
            let embedded = p.get("embedded_fonts").and_then(Value::as_bool).unwrap_or(true);
            let fonts = state.get_or_build_fonts(embedded);
            return Ok(json!(fonts.families()));
        }
        "close" => {
            state.active = Active::None;
            return Ok(json!(true));
        }
        "open" => {
            if let Some(cache_key) = str_of("cache_key")
                && state.cache.contains_key(cache_key)
            {
                state.touch_cache(cache_key);
                state.active = Active::Cached(cache_key.to_string());
                let ed = state.cache.get(cache_key).expect("checked");
                return Ok(json!({
                    "pages": ed.session().page_count(),
                    "layout_ms": 0.0,
                    "problems": ed.session().problems(),
                    "warnings": ed.session().warnings(),
                    "diagnostics": ed.diagnostics(),
                    "cache_hit": true,
                }));
            }

            let doc = match (p.get("doc"), str_of("path")) {
                (Some(d), _) => Document::from_value(d.clone()).map_err(|e| anyhow!(e))?,
                (None, Some(path)) => Document::from_json(&std::fs::read_to_string(path)?).map_err(|e| anyhow!(e))?,
                _ => return Err(anyhow!("open needs doc or path")),
            };
            let problems = matenadar_model::validate(&doc);
            if !problems.is_empty() {
                return Err(anyhow!("the document has problems: {}", serde_json::to_string(&problems)?));
            }
            let defer_check = p.get("check").and_then(Value::as_bool) == Some(false)
                || p.get("defer_check").and_then(Value::as_bool) == Some(true);
            let opts = check_options(p.get("check").unwrap_or(&Value::Null))?;
            let font_dirs: Vec<PathBuf> = p
                .get("fonts")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(PathBuf::from).collect())
                .unwrap_or_default();
            let has_explicit_embedded = p.get("embedded_fonts").is_some();
            let embedded = p.get("embedded_fonts").and_then(Value::as_bool).unwrap_or(true);
            let default_system = !has_explicit_embedded && state.font_buffers.is_empty();
            let system_fonts = p.get("system_fonts").and_then(Value::as_bool).unwrap_or(default_system);

            let (paths, fonts, files) = if !system_fonts && font_dirs.is_empty() && str_of("root").is_none() {
                let paths = Paths { root: PathBuf::new(), font_dirs: vec![], system_fonts: false };
                let fonts = state.get_or_build_fonts(embedded);
                (paths, fonts, state.files.clone())
            } else {
                let root = PathBuf::from(str_of("root").unwrap_or("."));
                let paths = Paths {
                    root: root.canonicalize().unwrap_or(root),
                    font_dirs,
                    system_fonts,
                };
                let fonts = if !system_fonts && paths.font_dirs.is_empty() && doc.fonts.is_empty() {
                    state.get_or_build_fonts(embedded)
                } else if system_fonts && paths.font_dirs.is_empty() && doc.fonts.is_empty() {
                    state.get_system_fonts()
                } else {
                    Arc::new(paths.fonts_for(&doc))
                };
                let files = if str_of("root").is_some() {
                    Files::at(&paths.root)
                } else {
                    state.files.clone()
                };
                (paths, fonts, files)
            };

            let s = Session::with_files(doc, paths, fonts, files).map_err(|e| anyhow!("{e}"))?;
            let layout_ms = s.compile_time().as_secs_f64() * 1000.0;
            let editor = if defer_check { Editor::new_deferred(s, opts) } else { Editor::new(s, opts) };
            let diagnostics = if defer_check { Vec::new() } else { editor.diagnostics() };
            let out = json!({
                "pages": editor.session().page_count(),
                "layout_ms": layout_ms,
                "problems": editor.session().problems(),
                "warnings": editor.session().warnings(),
                "diagnostics": diagnostics,
                "cache_hit": false,
            });
            if let Some(cache_key) = str_of("cache_key") {
                state.insert_cache(cache_key.to_string(), editor);
            } else {
                state.active = Active::Owned(editor);
            }
            return Ok(out);
        }
        _ => {}
    }

    let bleed = p.get("bleed").and_then(Value::as_bool).unwrap_or(false);
    let page = || num_of("page").map(|n| n as usize);
    let scale = || -> Result<f32> {
        match (p.get("scale").and_then(Value::as_f64), p.get("dpi").and_then(Value::as_f64)) {
            (Some(s), _) => Ok(s as f32),
            (None, Some(d)) => Ok((d / 72.0) as f32),
            _ => Ok(100.0 / 72.0),
        }
    };

    // Read-only methods (safe on cached editors without evicting from cache).
    match method {
        "pages" => return Ok(json!(state.editor_ref()?.session().pages())),
        "spreads" => {
            let n = state.editor_ref()?.session().page_count();
            let mut spreads = vec![json!([1])];
            let mut idx = 2;
            while idx <= n {
                spreads.push(if idx < n { json!([idx, idx + 1]) } else { json!([idx]) });
                idx += 2;
            }
            return Ok(json!(spreads));
        }
        "fingerprint" => return Ok(json!(state.editor_ref()?.session().fingerprints())),
        "fonts_used" => return Ok(json!(state.editor_ref()?.session().fonts_used())),
        "notes" => return Ok(json!(state.editor_ref()?.session().notes(page()?))),
        "diagnostics" => return Ok(json!(state.editor_ref()?.diagnostics())),
        "check" => {
            let e = state.editor_ref()?;
            return Ok(serde_json::to_value(check(e.session(), &check_options(p)?))?);
        }
        "layout" => {
            let e = state.editor_ref()?;
            let wanted: Option<Vec<usize>> = p.get("pages").and_then(|v| serde_json::from_value(v.clone()).ok());
            return Ok(serde_json::to_value(inspect::report_on(e.session(), wanted.as_deref()))?);
        }
        "hit" => return Ok(json!(state.editor_ref()?.hit(page()?, num_of("x")?, num_of("y")?))),
        "rects" => return Ok(json!(state.editor_ref()?.rects(id_of()?))),
        "node" => return Ok(state.editor_ref()?.node(id_of()?).unwrap_or(Value::Null)),
        "lines" => return Ok(json!(state.editor_ref()?.lines(id_of()?))),
        "locate" => {
            let e = state.editor_ref()?;
            return Ok(match e.session().locate(page()?, num_of("x")?, num_of("y")?) {
                Some((node, offset)) => json!({"node": node, "offset": offset}),
                None => Value::Null,
            });
        }
        "position" => {
            let e = state.editor_ref()?;
            return Ok(match e.session().position(id_of()?) {
                Some((pg, x, y)) => json!({"page": pg, "x": x, "y": y}),
                None => Value::Null,
            });
        }
        "caret" => {
            let e = state.editor_ref()?;
            return Ok(json!(e.caret(
                id_of()?,
                num_of("offset")? as usize,
                p.get("upstream").and_then(Value::as_bool).unwrap_or(false),
            )));
        }
        "offset_at" => return Ok(json!(state.editor_ref()?.offset_at(id_of()?, page()?, num_of("x")?, num_of("y")?))),
        "selection_rects" => return Ok(json!(state.editor_ref()?.selection_rects(id_of()?, num_of("start")? as usize, num_of("end")? as usize))),
        "text_lines" => return Ok(json!(state.editor_ref()?.text_lines(id_of()?))),
        "source" => return Ok(json!(state.editor_ref()?.session().source_export())),
        "document" => return Ok(serde_json::to_value(state.editor_ref()?.document())?),
        "patch" => return Ok(json!(state.editor_ref()?.patch())),
        "save" => {
            let out = str_of("out").ok_or_else(|| anyhow!("out"))?;
            std::fs::write(out, state.editor_ref()?.document().to_json())?;
            return Ok(json!({"out": out}));
        }
        "svg" => {
            let s = state.editor_ref()?.session();
            let pg = page()?;
            let svg = s.svg(pg, bleed).ok_or_else(|| anyhow!("no page {pg}"))?;
            if let Some(out) = str_of("out") {
                std::fs::write(out, &svg)?;
                return Ok(json!({"out": out, "bytes": svg.len()}));
            }
            return Ok(json!({"svg": svg}));
        }
        "png" => {
            let s = state.editor_ref()?.session();
            let pg = page()?;
            let dpi = scale()? * 72.0;
            let data = s.png(pg, dpi, bleed).ok_or_else(|| anyhow!("no page {pg}"))?;
            if let Some(out) = str_of("out") {
                std::fs::write(out, &data)?;
                return Ok(json!({"out": out, "bytes": data.len()}));
            }
            return Ok(json!({"data_base64": encode_base64(&data)}));
        }
        "rgba" => {
            let s = state.editor_ref()?.session();
            let pg = page()?;
            let (w, h, data) = s.rgba(pg, scale()?, bleed).ok_or_else(|| anyhow!("no page {pg}"))?;
            if let Some(out) = str_of("out") {
                let mut raw = Vec::with_capacity(8 + data.len());
                raw.extend_from_slice(&w.to_le_bytes());
                raw.extend_from_slice(&h.to_le_bytes());
                raw.extend_from_slice(&data);
                std::fs::write(out, &raw)?;
                return Ok(json!({"out": out, "width": w, "height": h, "bytes": raw.len()}));
            }
            return Ok(json!({"width": w, "height": h, "data_base64": encode_base64(&data)}));
        }
        "jpeg" => {
            let s = state.editor_ref()?.session();
            let pg = page()?;
            let dpi = scale()? * 72.0;
            let quality = p.get("quality").and_then(Value::as_u64).unwrap_or(82).clamp(1, 100) as u8;
            let supersample = p.get("supersample").and_then(Value::as_bool).unwrap_or(true);
            let (w, h, data) = s.jpeg(pg, dpi, bleed, quality, supersample).ok_or_else(|| anyhow!("no page {pg}"))?;
            if let Some(out) = str_of("out") {
                std::fs::write(out, &data)?;
                return Ok(json!({"out": out, "width": w, "height": h, "bytes": data.len()}));
            }
            return Ok(json!({"width": w, "height": h, "data_base64": encode_base64(&data)}));
        }
        "render" => {
            let s = state.editor_ref()?.session();
            let pg = page()?;
            let out = str_of("out").ok_or_else(|| anyhow!("out"))?;
            match str_of("format").unwrap_or("png") {
                "svg" => std::fs::write(out, s.svg(pg, bleed).ok_or_else(|| anyhow!("no page {pg}"))?)?,
                "jpeg" | "jpg" => {
                    let dpi = scale()? * 72.0;
                    let quality = p.get("quality").and_then(Value::as_u64).unwrap_or(82).clamp(1, 100) as u8;
                    let supersample = p.get("supersample").and_then(Value::as_bool).unwrap_or(true);
                    let (_, _, data) = s.jpeg(pg, dpi, bleed, quality, supersample).ok_or_else(|| anyhow!("no page {pg}"))?;
                    std::fs::write(out, data)?;
                }
                _ => {
                    let dpi = scale()? * 72.0;
                    std::fs::write(out, s.png(pg, dpi, bleed).ok_or_else(|| anyhow!("no page {pg}"))?)?;
                }
            }
            return Ok(json!({"out": out}));
        }
        "render_batch" => {
            let s = state.editor_ref()?.session();
            let pages: Vec<usize> = serde_json::from_value(p.get("pages").cloned().unwrap_or_else(|| json!([])))?;
            let out_dir = PathBuf::from(str_of("out_dir").ok_or_else(|| anyhow!("render_batch needs out_dir"))?);
            std::fs::create_dir_all(&out_dir)?;
            let format = str_of("format").unwrap_or("png").to_string();
            let dpi = scale()? * 72.0;
            let quality = p.get("quality").and_then(Value::as_u64).unwrap_or(82).clamp(1, 100) as u8;
            let supersample = p.get("supersample").and_then(Value::as_bool).unwrap_or(true);
            let files: Vec<Value> = pages
                .into_par_iter()
                .map(|pg| -> Result<Value> {
                    match format.as_str() {
                        "jpeg" | "jpg" => {
                            let (w, h, data) = s.jpeg(pg, dpi, bleed, quality, supersample).ok_or_else(|| anyhow!("no page {pg}"))?;
                            let file = out_dir.join(format!("p-{pg:04}.jpg"));
                            std::fs::write(&file, &data)?;
                            Ok(json!({"page": pg, "out": file, "width": w, "height": h, "bytes": data.len()}))
                        }
                        _ => {
                            let data = s.png(pg, dpi, bleed).ok_or_else(|| anyhow!("no page {pg}"))?;
                            let file = out_dir.join(format!("p-{pg:04}.png"));
                            std::fs::write(&file, &data)?;
                            Ok(json!({"page": pg, "out": file, "bytes": data.len()}))
                        }
                    }
                })
                .collect::<Result<Vec<_>>>()?;
            return Ok(json!({"pages": files}));
        }
        "blank_pages" => {
            let s = state.editor_ref()?.session();
            let dpi = p.get("dpi").and_then(Value::as_f64).unwrap_or(24.0) as f32;
            let threshold = p.get("threshold").and_then(Value::as_f64).unwrap_or(0.0004);
            return Ok(json!(s.blank_pages(dpi, threshold)));
        }
        "pdf" => {
            let s = state.editor_ref()?.session();
            let opts = parse_pdf_options(s, p)?;
            let data = s.pdf_with_options(&opts).map_err(|e| anyhow!("{e}"))?;
            if let Some(out) = str_of("out") {
                std::fs::write(out, &data)?;
                return Ok(json!({"out": out, "pages": s.page_count(), "bytes": data.len()}));
            }
            return Ok(json!({"data_base64": encode_base64(&data), "pages": s.page_count(), "bytes": data.len()}));
        }
        "epub" => {
            let s = state.editor_ref()?.session();
            let data = build_epub(s, p)?;
            if let Some(out) = str_of("out") {
                std::fs::write(out, &data)?;
                return Ok(json!({"out": out, "bytes": data.len()}));
            }
            return Ok(json!({"data_base64": encode_base64(&data), "bytes": data.len()}));
        }
        _ => {}
    }

    // Mutating methods: detach from LRU cache if needed.
    let e = state.editor_mut_for_edit()?;
    let edited = |r: std::result::Result<matenadar_typst::editor::Edited, matenadar_typst::EngineError>| -> Result<Value> {
        r.map(|x| json!(x)).map_err(|err| anyhow!("{err}"))
    };

    match method {
        "apply" => {
            let ops: Vec<Op> = serde_json::from_value(p.get("ops").cloned().unwrap_or_else(|| json!([])))?;
            match str_of("part") {
                Some("layout") => edited(e.edit_layout(ops)),
                None => edited(e.edit(ops)),
                Some(_) => Err(anyhow!("apply part must be layout, or omitted for automatic classification")),
            }
        }
        "set_words" => edited(e.set_words(id_of()?, p.get("content").cloned().ok_or_else(|| anyhow!("set_words needs content"))?)),
        "set_fields" => {
            let fields = p.get("fields").and_then(Value::as_object).ok_or_else(|| anyhow!("set_fields needs fields"))?;
            edited(e.set_fields(id_of()?, fields, p.get("style").and_then(Value::as_bool).unwrap_or(false)))
        }
        "break_before" => edited(e.break_before(id_of()?, str_of("to"))),
        "hide_on_page" => {
            let hide: Vec<String> = serde_json::from_value(p.get("hide").cloned().unwrap_or_else(|| json!([])))?;
            edited(e.hide_on_page(id_of()?, &hide))
        }
        "nudge" => {
            let lines = p.get("lines").and_then(Value::as_i64).ok_or_else(|| anyhow!("nudge needs lines"))?;
            Ok(json!(e.nudge(id_of()?, lines as i32).map_err(|err| anyhow!("{err}"))?))
        }
        "split_block" => {
            let offset = num_of("offset")? as usize;
            let end = p.get("end").and_then(Value::as_f64).map_or(offset, |n| n as usize);
            edited(e.split_block(id_of()?, offset, end, str_of("new_id").ok_or_else(|| anyhow!("split_block needs new_id"))?))
        }
        "join_block" => Ok(json!(e.join_block(id_of()?).map_err(|err| anyhow!("{err}"))?)),
        "mark_text" => edited(e.mark_text(
            id_of()?,
            num_of("start")? as usize,
            num_of("end")? as usize,
            str_of("field").ok_or_else(|| anyhow!("mark_text needs field"))?,
            p.get("value").cloned().unwrap_or(Value::Null),
        )),
        "undo" => edited(e.undo()),
        "redo" => edited(e.redo()),
        "rebase" => {
            e.rebase();
            Ok(json!(true))
        }
        other => Err(anyhow!("unknown method \"{other}\"")),
    }
}

fn build_epub(session: &Session, p: &Value) -> Result<Vec<u8>> {
    let str_of = |k: &str| p.get(k).and_then(Value::as_str);
    let cover_data = match str_of("cover") {
        Some(path) => {
            let data = if let Some(bytes) = session.files().read(path) {
                bytes.to_vec()
            } else if Path::new(path).is_file() {
                std::fs::read(path)?
            } else {
                return Err(anyhow!("no file {path}: give it with add_file first"));
            };
            let ext = path.rsplit('.').next().unwrap_or("jpg").to_ascii_lowercase();
            Some((data, ext))
        }
        None => None,
    };
    let opts = matenadar_epub::Options {
        layout: match str_of("layout") {
            Some("fixed") => matenadar_epub::Layout::Fixed,
            Some("reflowable") | None => matenadar_epub::Layout::Reflowable,
            Some(other) => return Err(anyhow!("layout is reflowable or fixed, not {other}")),
        },
        dpi: p.get("dpi").and_then(Value::as_f64).unwrap_or(150.0) as f32,
        embed_fonts: p.get("embed_fonts").and_then(Value::as_bool).unwrap_or(false),
        cover: None,
        cover_data,
        identifier: str_of("identifier").map(str::to_string),
        live_text: p.get("live_text").and_then(Value::as_bool).unwrap_or(true),
        modified: str_of("modified").map(str::to_string),
    };
    matenadar_epub::build_from(session, session.paths(), session.fonts().clone(), &opts).map_err(|e| anyhow!("{e}"))
}

fn check_options(p: &Value) -> Result<CheckOptions> {
    let mut o = CheckOptions::default();
    let parse_len = |v: Option<&Value>| -> Result<Option<f64>> {
        match v {
            Some(Value::Number(n)) => Ok(n.as_f64()),
            Some(Value::String(s)) => Ok(Some(matenadar_model::Length::parse(s).map_err(|e| anyhow!(e))?.resolve(11.0, 0.0))),
            Some(Value::Null) | None => Ok(None),
            Some(other) => Err(anyhow!("expected a length string or number, got {other}")),
        }
    };
    if let Some(v) = parse_len(p.get("safe"))? {
        o.safe_pt = v;
    }
    o.gutter_pt = parse_len(p.get("gutter"))?;
    if let Some(val) = p.get("safe_insets")
        && !val.is_null()
    {
        let obj = val
            .as_object()
            .ok_or_else(|| anyhow!("safe_insets must be an object with optional top/right/bottom/left"))?;
        o.safe_insets = Some(matenadar_typst::session::Sides {
            top: parse_len(obj.get("top"))?.unwrap_or(0.0),
            right: parse_len(obj.get("right"))?.unwrap_or(0.0),
            bottom: parse_len(obj.get("bottom"))?.unwrap_or(0.0),
            left: parse_len(obj.get("left"))?.unwrap_or(0.0),
        });
    }
    if let Some(ppi) = p.get("min_ppi").and_then(Value::as_f64) {
        o.min_ppi = ppi;
    }
    o.black_ink = p.get("ink").and_then(Value::as_str) == Some("black");
    if let Some(v) = p.get("check_overlaps").and_then(Value::as_bool) {
        o.check_overlaps = v;
    }
    Ok(o)
}

fn parse_pdf_options(session: &Session, p: &Value) -> Result<PdfOptions> {
    let mut standards = Vec::new();
    if let Some(s) = p.get("standard").and_then(Value::as_str) {
        standards.push(s.to_string());
    }
    if let Some(arr) = p.get("standards").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str() {
                standards.push(s.to_string());
            }
        }
    }
    let tagged = p.get("tagged").and_then(Value::as_bool);
    let max_ppi = p.get("max_ppi").and_then(Value::as_f64).map(|v| v as f32);
    let jpeg_quality = p.get("jpeg_quality").and_then(Value::as_u64).map(|v| v.clamp(1, 100) as u8);
    let mut attachments = Vec::new();
    if let Some(arr) = p.get("attachments").and_then(Value::as_array) {
        for item in arr {
            let name = item.get("name").and_then(Value::as_str).ok_or_else(|| anyhow!("attachment needs name"))?.to_string();
            let data = if let Some(path) = item.get("path").and_then(Value::as_str) {
                std::fs::read(path)?
            } else if let Some(b64) = item.get("data_base64").and_then(Value::as_str) {
                decode_base64(b64)?
            } else if let Some(src) = item.get("src").and_then(Value::as_str) {
                session
                    .files()
                    .read(src)
                    .ok_or_else(|| anyhow!("no file {src}: give it with add_file first"))?
                    .to_vec()
            } else {
                return Err(anyhow!("attachment \"{name}\" needs path, src, or data_base64"));
            };
            attachments.push(PdfAttachmentData {
                name,
                data,
                mime: item.get("mime").and_then(Value::as_str).map(str::to_string),
                description: item.get("description").and_then(Value::as_str).map(str::to_string),
                relationship: item.get("relationship").and_then(Value::as_str).map(str::to_string),
            });
        }
    }
    Ok(PdfOptions {
        standards,
        tagged,
        attachments,
        max_ppi,
        jpeg_quality,
        timestamp: p.get("timestamp").and_then(Value::as_str).map(str::to_string),
    })
}

fn fnv1a_128(data: &[u8]) -> u128 {
    let mut hash: u128 = 0x6c62272e07bb014262b821756295c58d;
    for &b in data {
        hash ^= b as u128;
        hash = hash.wrapping_mul(0x0000000001000000000000000000013b);
    }
    hash
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 63) as usize] as char } else { '=' });
    }
    out
}

fn decode_base64(input: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for b in input.bytes() {
        if b.is_ascii_whitespace() || b == b'=' {
            continue;
        }
        let val = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' => 62,
            b'/' => 63,
            _ => return Err(anyhow!("invalid base64 byte")),
        };
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_doc() -> Value {
        json!({
            "matenadar": "1",
            "meta": { "title": "Serve Apply Test" },
            "design": {
                "masters": {
                    "body": {
                        "width": "6in",
                        "height": "9in",
                        "margins": { "top": "0.75in", "bottom": "0.75in", "inside": "0.75in", "outside": "0.75in" }
                    }
                }
            },
            "content": [
                {
                    "type": "section",
                    "id": "s1",
                    "master": "body",
                    "flow": [
                        { "type": "p", "id": "p1", "text": "Hello world." }
                    ]
                }
            ]
        })
    }

    #[test]
    fn apply_preserves_owned_and_detaches_cached_sessions() {
        let mut state = State::new();
        // 1. Owned (uncached) session: valid edit + rejected edit both preserve the active session.
        let opened = handle(&mut state, "open", &json!({ "doc": sample_doc(), "system_fonts": false, "embedded_fonts": false })).expect("open owned");
        assert_eq!(opened["pages"], 1);

        let applied = handle(
            &mut state,
            "apply",
            &json!({ "ops": [{ "op": "set", "id": "p1", "path": "/text", "value": "Updated text." }] }),
        )
        .expect("apply on owned session");
        assert!(applied.is_object());

        // Rejected edit must fail cleanly without dropping the owned session!
        let refused = handle(
            &mut state,
            "apply",
            &json!({ "ops": [{ "op": "set", "id": "nonexistent", "path": "/text", "value": "Nope." }] }),
        );
        assert!(refused.is_err());

        let doc = handle(&mut state, "document", &json!({})).expect("document still active after rejected apply");
        assert_eq!(doc["content"][0]["flow"][0]["text"], "Updated text.");

        // 2. Cached session: apply detaches from LRU cache without corrupting cache_key or losing session.
        let cached = handle(
            &mut state,
            "open",
            &json!({ "doc": sample_doc(), "cache_key": "k1", "system_fonts": false, "embedded_fonts": false }),
        )
        .expect("open cached");
        assert_eq!(cached["cache_hit"], false);
        assert!(state.cache.contains_key("k1"));

        handle(
            &mut state,
            "apply",
            &json!({ "ops": [{ "op": "set", "id": "p1", "path": "/text", "value": "Detached." }] }),
        )
        .expect("apply detaches cached session");
        assert!(!state.cache.contains_key("k1"));

        let doc2 = handle(&mut state, "document", &json!({})).expect("detached document active");
        assert_eq!(doc2["content"][0]["flow"][0]["text"], "Detached.");
    }
}
