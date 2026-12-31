// Core Matenadar WebAssembly wrapper shared by Node (matenadar.js) and
// browser/worker (matenadar.browser.js) entrypoints.

const encoder = new TextEncoder();
const decoder = new TextDecoder();

function bytes(data) {
  if (data instanceof Uint8Array) return data;
  if (ArrayBuffer.isView(data)) return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
  return new Uint8Array(data);
}

function toBase64(buf) {
  if (typeof buf.toBase64 === "function") return buf.toBase64();
  let out = "";
  // In pieces of whole groups of three bytes, so that they join up.
  const piece = 3 * 4096;
  for (let i = 0; i < buf.length; i += piece) out += btoa(String.fromCharCode(...buf.subarray(i, i + piece)));
  return out;
}

/** Starts what it is given in order, at most `limit` at once, and gives a promise of each. */
function queue(limit) {
  const waiting = [];
  let running = 0;
  const next = () => {
    if (running === limit || waiting.length === 0) return;
    running++;
    const { work, resolve, reject } = waiting.shift();
    work().then(resolve, reject).finally(() => {
      running--;
      next();
    });
  };
  return (work) => {
    const result = new Promise((resolve, reject) => waiting.push({ work, resolve, reject }));
    // Whoever waits for it hears of a failure; until then nobody has to.
    result.catch(() => {});
    next();
    return result;
  };
}

/** How many files are read at once. */
const READS = 12;

export function createMatenadar(io, defaultWasmUrl) {
  // The bundled module is compiled once for as long as an engine uses it.
  let compiled = null;
  let compiling = null;

  async function bundled() {
    const module = compiled?.deref();
    if (module) return module;
    compiling ??= (async () => {
      const loaded = await io.loadWasmBytes(undefined, defaultWasmUrl);
      const module = await (loaded.response ? WebAssembly.compileStreaming(loaded.response) : WebAssembly.compile(loaded.bytes));
      compiled = new WeakRef(module);
      return module;
    })().finally(() => {
      compiling = null;
    });
    return compiling;
  }

  return class Matenadar {
    #x;

    /**
     * Loads the WebAssembly module. With no argument, loads the bundled
     * `matenadar.wasm` next to this module. Also accepts a URL/path, Response
     * (or promise of one), bytes, or a compiled WebAssembly.Module.
     */
    static async load(source) {
      const loaded = source == null ? { module: await bundled() } : await io.loadWasmBytes(source, defaultWasmUrl);
      let instance;
      if (loaded.module) {
        instance = await WebAssembly.instantiate(loaded.module, {});
      } else if (loaded.response) {
        ({ instance } = await WebAssembly.instantiateStreaming(loaded.response, {}));
      } else {
        ({ instance } = await WebAssembly.instantiate(loaded.bytes, {}));
      }
      return new Matenadar(instance.exports);
    }

    constructor(exports) {
      this.#x = exports;
    }

    // ---- Loading ----

    /**
     * Readies the engine's code for the first document, by opening and drawing a small one
     * of its own: some 50 ms well spent while fonts and pictures are on their way (a worker
     * started by client.js does it by itself). Does nothing while a document is open.
     */
    warmUp() {
      this.#x.mt_warm?.();
    }

    /** The font folders and files a document needs, as it names them under its root. */
    assets(doc) {
      return this.#call("assets", { doc });
    }

    /** Adds a font file (OTF, TTF or a collection). Returns how many faces it holds. */
    addFont(data) {
      return this.#done(this.#x.mt_font(...this.#put(bytes(data))), "json").faces;
    }

    /** Adds or replaces a picture or drawing at `path` under the document's root. */
    addFile(path, data) {
      this.#done(this.#x.mt_file(...this.#put(encoder.encode(path)), ...this.#put(bytes(data))), "json");
    }

    /** Registers image dimensions for `path` without requiring its bytes yet. */
    addFileMeta(path, width, height, { dpi, hash } = {}) {
      this.#call("add_file_meta", { path, width, height, ...(dpi !== undefined ? { dpi } : {}), ...(hash !== undefined ? { hash } : {}) });
    }

    /** Registers image dimensions for many assets in a single call. */
    addFilesMeta(entries) {
      return this.#call("add_files_meta", { entries });
    }

    /** Clears all files registered via `addFile` / `addFileMeta` (useful when switching documents). */
    clearFiles() {
      this.#call("clear_files", {});
    }

    /** Lays a document out. `check`: `{safe: "0.25in", gutter: "0.5in", min_ppi: 300}`, or `false` to defer checks until `diagnostics()`. */
    open(doc, check, options) {
      const params = { doc };
      if (check === false || options?.deferCheck) {
        params.defer_check = true;
      }
      if (check && typeof check === "object") {
        params.check = check;
      }
      return this.#call("open", params);
    }

    /**
     * Fonts from folders (in Node, read through), font files or URLs, or bytes: every
     * .otf, .ttf, .otc and .ttc found. Returns how many faces were added.
     */
    async addFonts(...sources) {
      const read = queue(READS);
      return this.#addEach(sources.flat().map((source) => read(async () => io.fontsAt(source, bytes))));
    }

    /** Adds fonts being read, in order. */
    async #addEach(reads) {
      let faces = 0;
      for (const read of reads) {
        for (const data of await read) faces += this.addFont(data);
      }
      return faces;
    }

    /**
     * Lays a document out with what it names, read under `root` (a folder in Node, a base
     * URL in a browser): the fonts in its font folders and its pictures. `fonts` adds more
     * folders, files or URLs (a browser can't list a folder, so give its fonts there).
     * Returns open's result and `missing`, the files that couldn't be read.
     */
    async openFrom(doc, { root = ".", fonts = [], check } = {}) {
      const { fonts: dirs, files } = this.assets(doc);
      const read = queue(READS);
      const folders = io.isUrl(root) ? [] : dirs.map((dir) => read(async () => io.fontsAt(await io.under(root, dir), bytes)));
      const given = [...fonts].flat().map((source) => read(async () => io.fontsAt(source, bytes)));
      const pictures = files.map((path) => read(async () => io.read(await io.under(root, path)).catch(() => null)));
      await this.#addEach([...folders, ...given]);
      const missing = [];
      const found = await Promise.all(pictures);
      files.forEach((path, i) => {
        if (found[i]) this.addFile(path, found[i]);
        else missing.push(path);
      });
      return { ...this.open(doc, check), missing };
    }

    /** The font families given. */
    fonts() {
      return this.#call("fonts", {});
    }

    close() {
      this.#call("close", {});
    }

    // ---- Pages ----

    /** Every page's trim, bleed, side, master and margins, in points. */
    pages() {
      return this.#call("pages", {});
    }

    /** Pages as they face each other: [[1], [2, 3], …]. */
    spreads() {
      return this.#call("spreads", {});
    }

    /** A page as SVG text. */
    svg(page, { bleed = false } = {}) {
      return this.#call("svg", { page, bleed }, "text");
    }

    /** A page as PNG bytes; `scale` is pixels per point (or give `dpi`). */
    png(page, { scale, dpi, bleed = false } = {}) {
      return this.#call("png", { page, scale, dpi, bleed }, "bytes");
    }

    /** A page rendered over white paper as JPEG bytes. */
    jpeg(page, { scale, dpi, bleed = false, quality = 82, supersample = true } = {}) {
      return this.#call("jpeg", { page, scale, dpi, bleed, quality, supersample }, "bytes");
    }

    /** 1-based numbers of effectively blank pages (`ink_fraction < threshold` at `dpi`). */
    blankPages({ dpi = 24, threshold = 0.0004 } = {}) {
      return this.#call("blank_pages", { dpi, threshold });
    }

    /** A page as pixels for a canvas: `{width, height, data}` (straight RGBA). */
    rgba(page, { scale = 1, bleed = false } = {}) {
      const out = this.#call("rgba", { page, scale, bleed }, "bytes");
      const head = new DataView(out.buffer, out.byteOffset, 8);
      return { width: head.getUint32(0, true), height: head.getUint32(4, true), data: new Uint8ClampedArray(out.buffer, out.byteOffset + 8) };
    }

    /**
     * The whole document as PDF bytes.
     * Optional `options`: `{ standard?, standards?, tagged?, attachments?, max_ppi? }` (or `maxPpi`).
     * Each attachment: `{ name, data?: Uint8Array | ArrayBuffer | string, src?, mime?, description?, relationship? }`.
     */
    pdf(options = {}) {
      const params = {};
      if (options.standard !== undefined) params.standard = options.standard;
      if (options.standards !== undefined) params.standards = options.standards;
      if (options.tagged !== undefined) params.tagged = options.tagged;
      if (options.timestamp !== undefined) params.timestamp = options.timestamp;
      const maxPpi = options.max_ppi ?? options.maxPpi;
      if (maxPpi !== undefined) params.max_ppi = maxPpi;
      const jpegQuality = options.jpeg_quality ?? options.jpegQuality;
      if (jpegQuality !== undefined) params.jpeg_quality = jpegQuality;
      if (options.attachments !== undefined) {
        params.attachments = options.attachments.map((att) => {
          const item = { name: att.name };
          if (att.mime !== undefined) item.mime = att.mime;
          if (att.description !== undefined) item.description = att.description;
          if (att.relationship !== undefined) item.relationship = att.relationship;
          if (att.data !== undefined) {
            const raw = typeof att.data === "string" ? encoder.encode(att.data) : bytes(att.data);
            item.data_base64 = toBase64(raw);
          } else if (att.src !== undefined) {
            item.src = att.src;
          }
          return item;
        });
      }
      return this.#call("pdf", params, "bytes");
    }

    /** Speaker notes for a 1-based page, or null if none. */
    notes(page) {
      return this.#call("notes", { page });
    }

    /** A hash per page; `matenadar fingerprint` gives the same for the same pages. */
    fingerprint() {
      return this.#call("fingerprint", {});
    }

    /** The faces the layout drew with, and on which pages; `matenadar fonts --used` gives the server's. */
    fontsUsed() {
      return this.#call("fonts_used", {});
    }

    // ---- Finding ----

    /** What is under a point, or null: `{id, kind, page, rect, offset?, element?, ancestors}`. */
    hit(page, x, y) {
      return this.#call("hit", { page, x, y });
    }

    /** A node's extent on each page it reaches. */
    rects(id) {
      return this.#call("rects", { id });
    }

    /** A node as JSON, or null. */
    node(id) {
      return this.#call("node", { id });
    }

    /** How many lines a paragraph sets in. */
    lines(id) {
      return this.#call("lines", { id });
    }

    /** The node and byte offset under a point, or null. */
    locate(page, x, y) {
      return this.#call("locate", { page, x, y });
    }

    /** Where a node starts, `{page, x, y}`, or null. */
    position(id) {
      return this.#call("position", { id });
    }

    /** Every node on every page (or those listed), with its extent. */
    layout(pages) {
      return this.#call("layout", pages ? { pages } : {});
    }

    /** The document as it stands. */
    document() {
      return this.#call("document", {});
    }

    // ---- Words on the page (offsets are bytes of the node's plain text, UTF-8) ----

    /** The caret before a byte of a node's words, `{page, x, y, h}` (y is the line's top), or null. `upstream` keeps it at the end of a line that breaks there. */
    caret(id, offset, { upstream = false } = {}) {
      return this.#call("caret", { id, offset, upstream });
    }

    /** The place in a node's words nearest a point on a page, or null. */
    offsetAt(id, page, x, y) {
      return this.#call("offset_at", { id, page, x, y });
    }

    /** A rectangle per line over the words `start..end`: `[{page, rect}]`. */
    selectionRects(id, start, end) {
      return this.#call("selection_rects", { id, start, end });
    }

    /** The lines a node's words set in: `[{page, rect, start, end}]`. */
    textLines(id) {
      return this.#call("text_lines", { id });
    }

    /** The program the engine generated, `{text, prelude, nodes: [{id, kind, start, end}]}`, in UTF-16 offsets. */
    source() {
      return this.#call("source", {});
    }

    // ---- Editing: each call is one step to undo ----

    /** Matenadar operations, applied together. part: "layout" keeps a composition batch entirely in the layout patch. */
    apply(ops, { part } = {}) {
      return this.#call("apply", { ops: Array.isArray(ops) ? ops : [ops], ...(part ? { part } : {}) });
    }

    /** A paragraph's or heading's words, as runs (marks are run fields). */
    setWords(id, content) {
      return this.#call("set_words", { id, content });
    }

    insertText(id, offset, text) {
      return this.apply({ op: "insert-text", id, offset, text });
    }

    deleteText(id, start, end) {
      return this.apply({ op: "delete-text", id, start, end });
    }

    /** A block placed after (or `{before}`) a sibling: `insertBlock({after: "p-1"}, block)`. */
    insertBlock(where, block) {
      return this.apply({ op: "insert", ...where, value: block });
    }

    removeBlock(id) {
      return this.apply({ op: "remove", id });
    }

    /** Splits a paragraph or heading at a byte of its words; the words after go to a new block `newId` after it. With `end`, the words `offset..end` go first (Enter over a selection), in the same step. */
    splitBlock(id, offset, newId, end = offset) {
      return this.#call("split_block", { id, offset, end, new_id: newId });
    }

    /** Joins a paragraph or heading to the one before it: `{into, offset, ...edited}`, where its words now start. */
    joinBlock(id) {
      return this.#call("join_block", { id });
    }

    /** Marks the words `start..end`: `em`, `strong`, `span`, `color`, `size`, `tracking`, `case`…; null takes the mark off. */
    markText(id, start, end, field, value) {
      return this.#call("mark_text", { id, start, end, field, value });
    }

    /** Fields of a node (null removes one). With `{style: true}`, a paragraph's or heading's style overrides. */
    setFields(id, fields, { style = false } = {}) {
      return this.#call("set_fields", { id, fields, style });
    }

    /** A picture: `src`, `crop` ({x, y, w, h} fractions), `fit`, `focus`, `w`, `h`, `x`, `y`, `opacity`… */
    setPicture(id, fields) {
      return this.setFields(id, fields);
    }

    /** Spacing, alignment and keeps: `space_before`, `space_after`, `align`, `keep_with_next`, `keep_together`… */
    setBlock(id, fields) {
      return this.setFields(id, fields, { style: true });
    }

    /** A placed element's frame: `{x, y, w, h, rotate}`. */
    moveFrame(id, frame) {
      return this.setFields(id, frame);
    }

    /** Starts a node on a new page ("page", "recto", "verso"), or with null takes such a break back. */
    breakBefore(id, to = "page") {
      return this.#call("break_before", { id, to });
    }

    /** Leaves master elements (a folio, a running head) off the page where the node lands; [] puts them back. */
    hideOnPage(id, hide) {
      return this.#call("hide_on_page", { id, hide });
    }

    /** Sets a paragraph a line shorter (-1) or longer (+1) by the least tracking that does it. */
    nudge(id, lines) {
      return this.#call("nudge", { id, lines });
    }

    undo() {
      return this.#call("undo", {});
    }

    redo() {
      return this.#call("redo", {});
    }

    // ---- Results ----

    /** Issues now: overflow, widows, orphans, text in the margin, missing glyphs, low resolution… */
    diagnostics() {
      return this.#call("diagnostics", {});
    }

    /** A full check with other settings. */
    check(options = {}) {
      return this.#call("check", options);
    }

    /**
     * The open document as an EPUB 3, as bytes. `layout`: "reflowable" (default) or "fixed",
     * each page a picture with its typeset words over it as live text (`liveText: false`
     * leaves them in the picture). `dpi` of page pictures (150), `embedFonts` (reflowable),
     * `identifier`, `cover` (a file given with addFile), `modified` (default now).
     */
    epub({ layout = "reflowable", dpi, embedFonts = false, liveText = true, identifier, cover, modified } = {}) {
      modified ??= new Date().toISOString().replace(/\.\d+Z$/, "Z");
      return this.#call("epub", { layout, dpi, embed_fonts: embedFonts, live_text: liveText, identifier, cover, modified }, "bytes");
    }

    /** The module's memory now, in bytes (it only grows, so this is its peak). */
    memory() {
      return this.#x.memory.buffer.byteLength;
    }

    /** The edits since the document opened (or the last rebase): `{words, touched, layout}`. */
    patch() {
      return this.#call("patch", {});
    }

    /** Makes the document as it stands the patch's base (after saving the patch); forgets undo. */
    rebase() {
      this.#call("rebase", {});
    }

    // ---- The protocol ----

    #call(method, params, kind = "json") {
      const request = encoder.encode(JSON.stringify({ method, params }));
      return this.#done(this.#x.mt_call(...this.#put(request)), kind);
    }

    #put(data) {
      const ptr = this.#x.mt_alloc(data.length) >>> 0;
      new Uint8Array(this.#x.memory.buffer, ptr, data.length).set(data);
      return [ptr, data.length];
    }

    #done(status, kind) {
      const ptr = this.#x.mt_result_ptr() >>> 0;
      const out = new Uint8Array(this.#x.memory.buffer, ptr, this.#x.mt_result_len() >>> 0);
      // Text is read where it lies; bytes leave as a copy.
      const result = status === 0 && kind === "bytes" ? out.slice() : decoder.decode(out);
      if (typeof this.#x.mt_clear_result === "function") this.#x.mt_clear_result();
      if (status !== 0) throw new Error(result);
      return kind === "json" ? JSON.parse(result) : result;
    }
  };
}
