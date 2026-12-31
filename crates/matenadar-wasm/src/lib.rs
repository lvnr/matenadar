//! Matenadar in WebAssembly: one document laid out in memory, edited with
//! operations and rendered to SVG, PNG or PDF, in a browser or any other
//! WebAssembly host. There is no file system, so fonts and the document's
//! pictures are handed over as bytes. `js/matenadar.js` wraps it.
//!
//! The protocol, for hosts without the wrapper: get a buffer from
//! `mt_alloc`, copy bytes into it and pass it to a call, which takes it
//! over. Every call returns 0 on success or 1 on failure and leaves its
//! result (or the error) at `mt_result_ptr` / `mt_result_len` until the
//! next call.
//!
//! - `mt_font(font)`: adds a font file (OTF, TTF or a collection).
//! - `mt_file(path, data)`: adds or replaces a picture or drawing under the
//!   document's asset root (`images/plate.jpg`).
//! - `mt_call(request)`: `{"method": …, "params": {…}}`, much as in
//!   `matenadar serve`. Results are JSON, except `svg` (text) and `png`
//!   and `pdf` (bytes).
//! - `mt_warm()`: readies the engine's code while there is no document yet.
//!
//! Methods (`js/matenadar.js` names them in camelCase):
//!
//! - Loading: `assets` `{doc}` (the files to fetch), `open` `{doc, check}`,
//!   `close`, `fonts`.
//! - Pages: `pages`, `spreads`, `svg` `{page, bleed}`, `png` `{page, scale
//!   | dpi, bleed}`, `rgba` `{page, scale, bleed}` (8 bytes of width and
//!   height, little-endian, then the pixels), `pdf`, `fingerprint`,
//!   `fonts_used`.
//! - Finding: `hit` `{page, x, y}`, `rects` `{id}`, `node` `{id}`, `lines`
//!   `{id}`, `locate`, `position` `{id}`, `layout` `{pages}`, `document`.
//! - Editing, each one step to undo: `apply` `{ops}`, `set_words` `{id,
//!   content}`, `set_fields` `{id, fields, style}`, `break_before` `{id,
//!   to}`, `hide_on_page` `{id, hide}`, `nudge` `{id, lines}`; then `undo`,
//!   `redo`.
//! - Results: `diagnostics`, `check` `{safe, gutter, safe_insets, min_ppi, ink, check_overlaps}`, `patch`,
//!   `rebase`; `epub` `{layout, dpi, embed_fonts, live_text, identifier,
//!   cover, modified}` (bytes; `cover` is a file given with `mt_file`, and
//!   `modified` the time, which WebAssembly can't read).

use std::alloc::Layout;
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;

use matenadar_model::{Document, Op};
use matenadar_typst::{CheckOptions, Editor, Files, Fonts, Paths, PdfAttachmentData, PdfOptions, Session, check, inspect};
use serde::Serialize;
use serde_json::{Value, json};
use typst::foundations::Bytes;
use typst::text::Font;

#[derive(Default)]
struct Engine {
    /// Every face of the font files given.
    fonts: Vec<Font>,
    /// The font set, built when a document opens; a new font drops it.
    built: Option<Arc<Fonts>>,
    files: Files,
    editor: Option<Editor>,
    result: Vec<u8>,
}

thread_local! {
    static ENGINE: RefCell<Engine> = RefCell::new(Engine::default());
}

enum Out {
    Text(String),
    Bytes(Vec<u8>),
}

type Result<T> = std::result::Result<T, String>;

/// A result as JSON.
fn json_of(value: impl Serialize) -> Out {
    Out::Text(serde_json::to_string(&value).expect("results can be written as JSON"))
}

/// A buffer of `len` bytes for the host to fill and pass to a call.
#[unsafe(no_mangle)]
pub extern "C" fn mt_alloc(len: usize) -> *mut u8 {
    if len == 0 {
        return std::ptr::NonNull::dangling().as_ptr();
    }
    // SAFETY: the layout has a non-zero size.
    unsafe { std::alloc::alloc(Layout::array::<u8>(len).expect("buffer size")) }
}

#[unsafe(no_mangle)]
pub extern "C" fn mt_result_ptr() -> *const u8 {
    ENGINE.with_borrow(|e| e.result.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn mt_result_len() -> usize {
    ENGINE.with_borrow(|e| e.result.len())
}

/// Releases the last result buffer back to the allocator so large PDFs/EPUBs/renders
/// are not kept pinned on the WebAssembly heap after the host copies them out.
#[unsafe(no_mangle)]
pub extern "C" fn mt_clear_result() {
    ENGINE.with_borrow_mut(|e| {
        e.result = Vec::new();
    });
}

/// Takes back a buffer from `mt_alloc`.
///
/// # Safety
/// `ptr` must come from `mt_alloc(len)` and not have been taken before.
unsafe fn take(ptr: *mut u8, len: usize) -> Vec<u8> {
    if len == 0 {
        return Vec::new();
    }
    // SAFETY: allocated by `mt_alloc` with exactly this size and alignment.
    unsafe { Vec::from_raw_parts(ptr, len, len) }
}

/// Runs `f` on the engine and keeps what it gives as the result.
fn run(f: impl FnOnce(&mut Engine) -> Result<Out>) -> u32 {
    ENGINE.with_borrow_mut(|e| {
        let (status, result) = match f(e) {
            Ok(Out::Text(t)) => (0, t.into_bytes()),
            Ok(Out::Bytes(b)) => (0, b),
            Err(msg) => (1, msg.into_bytes()),
        };
        e.result = result;
        status
    })
}

/// Adds a font file.
///
/// # Safety
/// The buffer must come from `mt_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mt_font(ptr: *mut u8, len: usize) -> u32 {
    let data = unsafe { take(ptr, len) };
    run(|e| {
        let before = e.fonts.len();
        e.fonts.extend(Font::iter(Bytes::new(data)));
        let faces = e.fonts.len() - before;
        if faces == 0 {
            return Err("not a font file".into());
        }
        e.built = None;
        Ok(json_of(json!({"faces": faces})))
    })
}

/// Adds or replaces a file under the document's asset root. Open documents
/// see it at their next operation.
///
/// # Safety
/// Both buffers must come from `mt_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mt_file(path: *mut u8, path_len: usize, data: *mut u8, data_len: usize) -> u32 {
    let (path, data) = unsafe { (take(path, path_len), take(data, data_len)) };
    run(|e| {
        let path = String::from_utf8(path).map_err(|_| "the path is not UTF-8")?;
        if path.split('/').any(|c| c == "..") {
            return Err(format!("file paths may not leave the asset root: {path}"));
        }
        e.files.give(&path, data);
        Ok(json_of(true))
    })
}

/// Calls a method: `{"method": …, "params": {…}}`.
///
/// # Safety
/// The buffer must come from `mt_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mt_call(ptr: *mut u8, len: usize) -> u32 {
    let request = unsafe { take(ptr, len) };
    run(|e| {
        let mut req: Value = serde_json::from_slice(&request).map_err(|err| format!("the request is not JSON: {err}"))?;
        drop(request);
        let mut params = req.get_mut("params").map(Value::take).unwrap_or_default();
        let doc = params.get_mut("doc").map(Value::take);
        let method = req.get("method").and_then(Value::as_str).ok_or("the request has no method")?;
        e.call(method, &params, doc)
    })
}

/// Opens and draws a small page of its own and forgets it again. Hosts compile a function
/// when it is first called, and that is half of what a first short document waits for: a
/// host with time to spare before it (its fonts are on their way, say) can have it done by
/// then. With a document open there is nothing to ready. Leaves the last result as it is.
#[unsafe(no_mangle)]
pub extern "C" fn mt_warm() {
    if ENGINE.with_borrow(|e| e.editor.is_some()) {
        return;
    }
    let words = "A page of ordinary words, with no font to set them in.";
    let doc = json!({
        "matenadar": "1",
        "meta": {"title": words},
        "design": {
            "base": {"font": "None", "size": 11, "line_height": 1.4, "align": "justify", "hyphenate": true},
            "masters": {"m": {"width": 360, "height": 576, "margins": {"top": 54, "bottom": 54, "inside": 54, "outside": 54}}}
        },
        "content": [
            {"type": "section", "id": "s", "master": "m", "flow": [
                {"type": "p", "id": "p", "content": [words, {"text": "some of them", "em": true}, "."]}
            ]},
            {"type": "page", "id": "q", "master": "m", "elements": [
                {"type": "rect", "id": "b", "x": 10, "y": 10, "w": 50, "h": 50, "fill": "#ff0000"},
                {"type": "text", "id": "t", "x": 40, "y": 40, "w": 200, "h": 90, "text": words}
            ]}
        ]
    });
    let mut engine = Engine::default();
    let _ = engine.call("open", &Value::Null, Some(doc));
    let _ = engine.call("svg", &json!({"page": 1}), None);
    let _ = engine.call("close", &Value::Null, None);
}

impl Engine {
    /// The font set, built once for the faces given.
    fn font_set(&mut self) -> Arc<Fonts> {
        self.built.get_or_insert_with(|| Arc::new(Fonts::from_faces(self.fonts.iter().cloned(), true))).clone()
    }

    /// Calls a method with its parameters, and with the document that was among them.
    fn call(&mut self, method: &str, p: &Value, doc: Option<Value>) -> Result<Out> {
        let str_of = |k: &str| p.get(k).and_then(Value::as_str);
        let num_of = |k: &str| p.get(k).and_then(Value::as_f64).ok_or_else(|| format!("{method} needs {k}"));
        let id_of = || str_of("id").ok_or_else(|| format!("{method} needs id"));
        let bleed = p.get("bleed").and_then(Value::as_bool).unwrap_or(false);
        match method {
            "clear_files" => {
                self.files.clear();
                return Ok(json_of(true));
            }
            "add_file_meta" => {
                let path = str_of("path").ok_or("add_file_meta needs path")?;
                if path.split('/').any(|c| c == "..") {
                    return Err(format!("file paths may not leave the asset root: {path}"));
                }
                let width = num_of("width")? as u32;
                let height = num_of("height")? as u32;
                let dpi = p.get("dpi").and_then(Value::as_f64);
                let hash = p
                    .get("hash")
                    .and_then(Value::as_str)
                    .map(|s| typst::utils::hash128(s.as_bytes()))
                    .unwrap_or_else(|| typst::utils::hash128(&(path, width, height)));
                self.files.give_meta(path, width, height, dpi, hash);
                return Ok(json_of(true));
            }
            "add_files_meta" => {
                let entries = p.get("entries").and_then(Value::as_array).ok_or("add_files_meta needs entries")?;
                let mut added = 0usize;
                for entry in entries {
                    let Some(path) = entry.get("path").and_then(Value::as_str) else { continue };
                    if path.split('/').any(|c| c == "..") {
                        return Err(format!("file paths may not leave the asset root: {path}"));
                    }
                    let Some(width) = entry.get("width").and_then(Value::as_f64).map(|v| v as u32) else { continue };
                    let Some(height) = entry.get("height").and_then(Value::as_f64).map(|v| v as u32) else { continue };
                    let dpi = entry.get("dpi").and_then(Value::as_f64);
                    let hash = entry
                        .get("hash")
                        .and_then(Value::as_str)
                        .map(|s| typst::utils::hash128(s.as_bytes()))
                        .unwrap_or_else(|| typst::utils::hash128(&(path, width, height)));
                    self.files.give_meta(path, width, height, dpi, hash);
                    added += 1;
                }
                return Ok(json_of(json!({"added": added})));
            }
            "assets" => {
                let raw = doc.ok_or("assets needs doc")?;
                let files = Document::assets_in_value(&raw);
                let doc = Document::from_value(raw)?;
                return Ok(json_of(json!({"fonts": doc.fonts, "files": files})));
            }
            "open" => {
                let doc = Document::from_value(doc.ok_or("open needs doc")?)?;
                let problems = matenadar_model::validate(&doc);
                if !problems.is_empty() {
                    return Err(format!("the document has problems: {}", json!(problems)));
                }
                let defer_check = p.get("check").and_then(Value::as_bool) == Some(false)
                    || p.get("defer_check").and_then(Value::as_bool) == Some(true);
                let opts = check_options(p.get("check").unwrap_or(&Value::Null))?;
                // Drop any prior document and its memoized layouts before allocating
                // the new one so reopening or switching books never doubles peak WASM RAM.
                self.editor = None;
                self.result = Vec::new();
                matenadar_typst::evict_cache();
                let fonts = self.font_set();
                let paths = Paths { root: PathBuf::new(), font_dirs: vec![], system_fonts: false };
                let s = Session::with_files(doc, paths, fonts, self.files.clone()).map_err(|e| e.to_string())?;
                let editor = if defer_check { Editor::new_deferred(s, opts) } else { Editor::new(s, opts) };
                let diagnostics = if defer_check { Vec::new() } else { editor.diagnostics() };
                let out = json!({"pages": editor.session().page_count(), "problems": editor.session().problems(), "warnings": editor.session().warnings(), "diagnostics": diagnostics});
                self.editor = Some(editor);
                return Ok(json_of(out));
            }
            "fonts" => {
                return Ok(json_of(self.font_set().families()));
            }
            "close" => {
                self.editor = None;
                self.result = Vec::new();
                matenadar_typst::evict_cache();
                return Ok(json_of(true));
            }
            _ => {}
        }
        let e = self.editor.as_mut().ok_or("open a document first")?;
        let page = || num_of("page").map(|n| n as usize);
        let scale = || -> Result<f32> {
            match (p.get("scale").and_then(Value::as_f64), p.get("dpi").and_then(Value::as_f64)) {
                (Some(s), _) => Ok(s as f32),
                (None, Some(d)) => Ok((d / 72.0) as f32),
                _ => Ok(100.0 / 72.0),
            }
        };
        let edited = |r: std::result::Result<matenadar_typst::editor::Edited, matenadar_typst::EngineError>| r.map(json_of).map_err(|e| e.to_string());
        Ok(match method {
            "pages" => json_of(e.session().page_infos()),
            "spreads" => {
                let n = e.session().page_count();
                let mut spreads = vec![vec![1]];
                spreads.extend((2..=n).step_by(2).map(|p| (p..=n.min(p + 1)).collect()));
                json_of(spreads)
            }
            "svg" => Out::Text(e.session().svg(page()?, bleed).ok_or("no such page")?),
            "png" => {
                let dpi = scale()? * 72.0;
                Out::Bytes(e.session().png(page()?, dpi, bleed).ok_or("no such page")?)
            }
            "jpeg" => {
                let dpi = scale()? * 72.0;
                let quality = p.get("quality").and_then(Value::as_u64).unwrap_or(82).clamp(1, 100) as u8;
                let supersample = p.get("supersample").and_then(Value::as_bool).unwrap_or(true);
                let (_, _, data) = e.session().jpeg(page()?, dpi, bleed, quality, supersample).ok_or("no such page")?;
                Out::Bytes(data)
            }
            "blank_pages" => {
                let dpi = p.get("dpi").and_then(Value::as_f64).unwrap_or(24.0) as f32;
                let threshold = p.get("threshold").and_then(Value::as_f64).unwrap_or(0.0004);
                json_of(e.session().blank_pages(dpi, threshold))
            }
            "rgba" => {
                let (w, h, data) = e.session().rgba(page()?, scale()?, bleed).ok_or("no such page")?;
                let mut out = Vec::with_capacity(8 + data.len());
                out.extend_from_slice(&w.to_le_bytes());
                out.extend_from_slice(&h.to_le_bytes());
                out.extend_from_slice(&data);
                Out::Bytes(out)
            }
            "pdf" => {
                let opts = pdf_options(e.session(), p)?;
                Out::Bytes(e.session().pdf_with_options(&opts).map_err(|e| e.to_string())?)
            }
            "notes" => json_of(e.session().notes(page()?)),
            "fingerprint" => json_of(e.session().fingerprints()),
            "fonts_used" => json_of(e.session().fonts_used()),
            "hit" => json_of(e.hit(page()?, num_of("x")?, num_of("y")?)),
            "rects" => json_of(e.rects(id_of()?)),
            "node" => json_of(e.node(id_of()?)),
            "lines" => json_of(e.lines(id_of()?)),
            "locate" => json_of(match e.session().locate(page()?, num_of("x")?, num_of("y")?) {
                Some((node, offset)) => json!({"node": node, "offset": offset}),
                None => Value::Null,
            }),
            "position" => json_of(match e.session().position(id_of()?) {
                Some((page, x, y)) => json!({"page": page, "x": x, "y": y}),
                None => Value::Null,
            }),
            "layout" => {
                let wanted: Option<Vec<usize>> = p.get("pages").and_then(|v| serde_json::from_value(v.clone()).ok());
                json_of(inspect::report_on(e.session(), wanted.as_deref()))
            }
            "document" => json_of(e.session().json()),
            "apply" => {
                let ops: Vec<Op> = serde_json::from_value(p.get("ops").cloned().unwrap_or(json!([]))).map_err(|e| e.to_string())?;
                match p.get("part").and_then(Value::as_str) {
                    Some("layout") => edited(e.edit_layout(ops))?,
                    None => edited(e.edit(ops))?,
                    Some(_) => return Err("apply part must be layout, or omitted for automatic classification".into()),
                }
            }
            "set_words" => edited(e.set_words(id_of()?, p.get("content").cloned().ok_or("set_words needs content")?))?,
            "set_fields" => {
                let fields = p.get("fields").and_then(Value::as_object).ok_or("set_fields needs fields")?;
                edited(e.set_fields(id_of()?, fields, p.get("style").and_then(Value::as_bool).unwrap_or(false)))?
            }
            "break_before" => edited(e.break_before(id_of()?, str_of("to")))?,
            "hide_on_page" => {
                let hide: Vec<String> = serde_json::from_value(p.get("hide").cloned().unwrap_or(json!([]))).map_err(|e| e.to_string())?;
                edited(e.hide_on_page(id_of()?, &hide))?
            }
            "nudge" => {
                let lines = p.get("lines").and_then(Value::as_i64).ok_or("nudge needs lines")?;
                json_of(e.nudge(id_of()?, lines as i32).map_err(|e| e.to_string())?)
            }
            "caret" => json_of(e.caret(id_of()?, num_of("offset")? as usize, p.get("upstream").and_then(Value::as_bool).unwrap_or(false))),
            "offset_at" => json_of(e.offset_at(id_of()?, page()?, num_of("x")?, num_of("y")?)),
            "selection_rects" => json_of(e.selection_rects(id_of()?, num_of("start")? as usize, num_of("end")? as usize)),
            "text_lines" => json_of(e.text_lines(id_of()?)),
            "split_block" => {
                let offset = num_of("offset")? as usize;
                let end = p.get("end").and_then(Value::as_f64).map_or(offset, |n| n as usize);
                edited(e.split_block(id_of()?, offset, end, str_of("new_id").ok_or("split_block needs new_id")?))?
            }
            "join_block" => json_of(e.join_block(id_of()?).map_err(|e| e.to_string())?),
            "mark_text" => edited(e.mark_text(
                id_of()?,
                num_of("start")? as usize,
                num_of("end")? as usize,
                str_of("field").ok_or("mark_text needs field")?,
                p.get("value").cloned().unwrap_or(Value::Null),
            ))?,
            "source" => json_of(e.session().source_export()),
            "undo" => edited(e.undo())?,
            "redo" => edited(e.redo())?,
            "diagnostics" => json_of(e.ensure_checked()),
            "check" => json_of(check(e.session(), &check_options(p)?)),
            "epub" => {
                let fonts = self.built.clone().ok_or("open a document first")?;
                Out::Bytes(epub(e.session(), fonts, p)?)
            }
            "patch" => json_of(e.patch()),
            "rebase" => {
                e.rebase();
                json_of(true)
            }
            other => return Err(format!("unknown method \"{other}\"")),
        })
    }
}

/// The open document as an EPUB: `{"layout": "reflowable" | "fixed", "dpi": 150,
/// "embed_fonts": false, "live_text": true, "identifier": "urn:isbn:…",
/// "cover": "images/cover.jpg", "modified": "2026-10-31T09:00:00Z"}`.
fn epub(session: &Session, fonts: Arc<Fonts>, p: &Value) -> Result<Vec<u8>> {
    let str_of = |k: &str| p.get(k).and_then(Value::as_str);
    let cover_data = match str_of("cover") {
        Some(path) => {
            let data = session.files().read(path).ok_or_else(|| format!("no file {path}: give it with addFile first"))?;
            let ext = path.rsplit('.').next().unwrap_or("jpg").to_ascii_lowercase();
            Some((data.to_vec(), ext))
        }
        None => None,
    };
    let opts = matenadar_epub::Options {
        layout: match str_of("layout") {
            Some("fixed") => matenadar_epub::Layout::Fixed,
            Some("reflowable") | None => matenadar_epub::Layout::Reflowable,
            Some(other) => return Err(format!("layout is reflowable or fixed, not {other}")),
        },
        dpi: p.get("dpi").and_then(Value::as_f64).unwrap_or(150.0) as f32,
        embed_fonts: p.get("embed_fonts").and_then(Value::as_bool).unwrap_or(false),
        cover: None,
        cover_data,
        identifier: str_of("identifier").map(str::to_string),
        live_text: p.get("live_text").and_then(Value::as_bool).unwrap_or(true),
        modified: str_of("modified").map(str::to_string),
    };
    let paths = Paths { root: PathBuf::new(), font_dirs: vec![], system_fonts: false };
    matenadar_epub::build_from(session, &paths, fonts, &opts)
}

/// Check settings: `{"safe": "0.25in", "gutter": "0.5in", "safe_insets": {"top": "24pt", "right": "18pt", "bottom": "48pt", "left": "18pt"}, "min_ppi": 300, "ink": "black", "check_overlaps": true}`.
fn check_options(p: &Value) -> Result<CheckOptions> {
    let mut o = CheckOptions::default();
    let parse_len = |v: Option<&Value>| -> Result<Option<f64>> {
        match v {
            Some(Value::Number(n)) => Ok(n.as_f64()),
            Some(Value::String(s)) => Ok(Some(matenadar_model::Length::parse(s)?.resolve(11.0, 0.0))),
            Some(Value::Null) | None => Ok(None),
            Some(other) => Err(format!("expected a length string or number, got {other}")),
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
            .ok_or_else(|| "safe_insets must be an object with optional top/right/bottom/left".to_string())?;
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

fn pdf_options(session: &Session, p: &Value) -> Result<PdfOptions> {
    if p.is_null() {
        return Ok(PdfOptions::default());
    }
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
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| "PDF attachment needs name".to_string())?
                .to_string();
            let data = if let Some(b64) = item.get("data_base64").and_then(Value::as_str) {
                decode_base64(b64)?
            } else if let Some(arr) = item.get("data").and_then(Value::as_array) {
                let mut buf = Vec::with_capacity(arr.len());
                for v in arr {
                    let n = v.as_u64().ok_or_else(|| format!("attachment \"{name}\" data must be bytes"))?;
                    buf.push(u8::try_from(n).map_err(|_| format!("attachment \"{name}\" byte out of range"))?);
                }
                buf
            } else if let Some(s) = item.get("data").and_then(Value::as_str) {
                s.as_bytes().to_vec()
            } else if let Some(src) = item.get("src").and_then(Value::as_str) {
                session
                    .files()
                    .read(src)
                    .ok_or_else(|| format!("no file {src}: give it with addFile first"))?
                    .to_vec()
            } else {
                return Err(format!("attachment \"{name}\" needs data, data_base64, or src"));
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
            _ => return Err("invalid base64 in PDF attachment".into()),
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
