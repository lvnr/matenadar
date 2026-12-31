// Types for matenadar.js and client.js. Lengths are points; positions are
// from the trim's top-left corner, x to the right and y down.

export type Json = null | boolean | number | string | Json[] | { [key: string]: Json };

/** A Matenadar document (docs/model.md). */
export type MatenadarDocument = { matenadar: "1"; [key: string]: Json };

/** A Matenadar operation (docs/model.md, "Operations"). Nodes are addressed by `id`. */
export type Op =
  | { op: "set"; id?: string; at?: string; path: string; value: Json }
  | { op: "unset"; id?: string; at?: string; path: string }
  | { op: "insert"; id?: string; at?: string; field?: string; index?: number; before?: string; after?: string; value: Json }
  | { op: "remove"; id?: string; at?: string }
  | { op: "move"; id?: string; at?: string; to: { id?: string; at?: string }; field: string; index?: number }
  | { op: "insert-text"; id?: string; at?: string; offset: number; text: string }
  | { op: "delete-text"; id?: string; at?: string; start: number; end: number };

export interface Rect {
  x0: number;
  y0: number;
  x1: number;
  y1: number;
}

export interface PageInfo {
  page: number;
  /** The page number as printed ("iv", "12"). */
  label: string;
  side: "recto" | "verso";
  /** The section or page it belongs to, and that item's master. */
  item: string | null;
  master: string | null;
  /** The trim box is [0, 0, w, h]. */
  trim: { w: number; h: number };
  /** How far the bleed reaches past each edge of the trim. */
  bleed: { top: number; right: number; bottom: number; left: number };
  /** The master's margins: the text area's distance from the trim. */
  margins: { top: number; bottom: number; inside: number; outside: number } | null;
  /** Speaker notes from the owning page, section, or spread (omitted from renders). */
  notes?: string;
}

export interface NodeRef {
  id: string;
  kind: string;
}

export interface Hit {
  /** The innermost node: a paragraph, heading, figure, element. */
  id: string;
  kind: string;
  page: number;
  /** The node's extent on this page. */
  rect: Rect;
  /** A byte offset into the node's plain text, when the point is on words. */
  offset?: number;
  /** The innermost placed element around it (a text frame, an image). */
  element?: NodeRef;
  ancestors: NodeRef[];
}

export interface Issue {
  severity: "error" | "warning" | "info";
  code: "overflow" | "text-in-margin" | "overlap" | "low-resolution" | "color-in-black-ink" | "missing-glyph" | "fallback-font" | "widow" | "orphan" | "missing-file" | "compiler";
  page?: number;
  node?: string;
  message: string;
}

/** What an edit, undo or redo did. */
export interface Edited {
  /** Pages to draw again (1-based), including new ones. */
  changed_pages: number[];
  page_count: number;
  /** Layout time; 0 in WebAssembly, which has no clock (time the call instead). */
  layout_ms: number;
  diagnostics: Issue[];
  can_undo: boolean;
  can_redo: boolean;
}

export interface Nudged extends Edited {
  lines_before: number;
  lines_after: number;
  /** The paragraph's tracking now, in ems. */
  tracking: number;
}

/** The edits since the document opened (or the last rebase). */
export interface Patch {
  /** Changes to the words, for syncing back to a source manuscript. */
  words: Op[];
  /** The nodes whose words changed; `node(id)` gives their words now (null: removed). */
  touched: string[];
  /** Changes to the layout, each field folded to its last setting, replayable via `matenadar apply`. */
  layout: Op[];
}

export interface UsedFont {
  family: string;
  weight: number;
  italic: boolean;
  /** Width in percent (100 is normal). */
  stretch: number;
  /** The file it was read from, on the command line; none for a font given as bytes. */
  file?: string;
  index?: number;
  pages: number[];
}

export interface Caret {
  page: number;
  x: number;
  /** The top of the line, in points from the trim's top-left corner. */
  y: number;
  h: number;
}

export interface TextLine {
  page: number;
  rect: Rect;
  /** The bytes of the node's words the line sets. */
  start: number;
  end: number;
}

/** A join: the block that took the words, and where they start in it. */
export interface Joined extends Edited {
  into: string;
  offset: number;
}

/** The generated Typst program; offsets in UTF-16 code units. */
export interface SourceExport {
  text: string;
  /** The length of Matenadar's own definitions at the program's start. */
  prelude: number;
  nodes: { id: string; kind: string; start: number; end: number }[];
}

export interface Opened {
  pages: number;
  problems: string[];
  warnings: string[];
  diagnostics: Issue[];
}

export interface CheckOptions {
  /** Live text this far inside the outer trim (default 0.25in). */
  safe?: string | number;
  /** The spine-side inside margin (defaults to a page-count-scaled spine gutter). */
  gutter?: string | number;
  /** Explicit asymmetric safe-area insets (overrides `safe` and `gutter`). */
  safe_insets?: { top?: string | number; right?: string | number; bottom?: string | number; left?: string | number };
  min_ppi?: number;
  /** Hold the pages to a black-ink interior even when the document doesn't say it is one. */
  ink?: "black" | "color";
  /** Flag bounding-box overlaps between distinct non-decorative placed text elements (default false). */
  check_overlaps?: boolean;
}

export interface RenderOptions {
  /** Pixels per point (1 = 72 dpi); or give `dpi`. */
  scale?: number;
  dpi?: number;
  /** Draw the bleed around the trim. */
  bleed?: boolean;
}

export interface Pixels {
  width: number;
  height: number;
  data: Uint8ClampedArray;
}

type Bytes = ArrayBuffer | ArrayBufferView;

/** A font or file source: bytes, a URL, or (in Node) a file or a folder read through. */
export type Source = Bytes | URL | string;

export type PdfStandard =
  | "1.4" | "1.5" | "1.6" | "1.7" | "2.0"
  | "a-1b" | "a-1a"
  | "a-2b" | "a-2u" | "a-2a"
  | "a-3b" | "a-3u" | "a-3a"
  | "a-4" | "a-4f" | "a-4e"
  | "ua-1";

export type PdfRelationship = "data" | "source" | "alternative" | "supplement" | "unspecified";

export interface PdfAttachmentInput {
  /** Filename stored inside the PDF (e.g. "factur-x.xml"). */
  name: string;
  /** Raw bytes or UTF-8 string content. Omit if using `src`. */
  data?: Bytes | string;
  /** Path of a file previously registered with `addFile()`. */
  src?: string;
  /** Optional MIME type (e.g. "text/xml", "application/xml"). */
  mime?: string;
  description?: string;
  relationship?: PdfRelationship;
}

export interface PdfOptions {
  /** Single PDF standard shorthand (e.g. "a-3b", "a-2b", "ua-1", "1.7"). */
  standard?: PdfStandard;
  /** Multiple PDF standards (e.g. ["a-2b", "ua-1"]). */
  standards?: PdfStandard[];
  /** Emit tagged PDF structure (inherits `doc.pdf.tagged`, default true). */
  tagged?: boolean;
  /** Extra programmatic embedded files merged with `doc.pdf.attachments`. */
  attachments?: PdfAttachmentInput[];
  /** Deterministic Lanczos-3 max PPI for oversized raster images (inherits `doc.print.max_ppi`). */
  max_ppi?: number;
  /** Alias for `max_ppi`. */
  maxPpi?: number;
  /** Optional JPEG quality (1-100) for re-encoding opaque color rasters as DCT JPEG when smaller. */
  jpeg_quality?: number;
  /** Alias for `jpeg_quality`. */
  jpegQuality?: number;
  /** Optional ISO-8601 UTC timestamp (`"YYYY-MM-DD"` or `"YYYY-MM-DDTHH:MM:SSZ"`). */
  timestamp?: string;
}

export interface EpubOptions {
  /** "reflowable" (default), or "fixed": each page a picture with its typeset words over it as live text. */
  layout?: "reflowable" | "fixed";
  /** Resolution of page pictures (150). */
  dpi?: number;
  /** Reflowable: put the faces in the book (only those licensed for it). */
  embedFonts?: boolean;
  /** Fixed: the typeset words as live text (default true); false leaves them in the pictures. */
  liveText?: boolean;
  /** An ISBN as `urn:isbn:…`; otherwise one made from the title. */
  identifier?: string;
  /** A file given with addFile, for the cover. */
  cover?: string;
  /** When the book was made, `CCYY-MM-DDThh:mm:ssZ`; default now. */
  modified?: string;
}
type BreakTo = "page" | "recto" | "verso" | null;

/** The engine's methods; client.js gives each as a promise. */
export interface JpegRenderOptions extends RenderOptions {
  /** JPEG quality (1-100, default 82). */
  quality?: number;
  /** 2x supersample below 200 dpi (default true). */
  supersample?: boolean;
}

export interface FileMetaEntry {
  path: string;
  width: number;
  height: number;
  dpi?: number;
  hash?: string;
}

export interface OpenOptions {
  /** Defer preflight diagnostics until `diagnostics()` is called. */
  deferCheck?: boolean;
}

export interface MatenadarApi {
  assets(doc: MatenadarDocument): { fonts: string[]; files: string[] };
  addFont(data: Bytes): number;
  addFile(path: string, data: Bytes): void;
  addFileMeta(path: string, width: number, height: number, options?: { dpi?: number; hash?: string }): void;
  addFilesMeta(entries: FileMetaEntry[]): { added: number };
  clearFiles(): void;
  open(doc: MatenadarDocument, check?: CheckOptions | false, options?: OpenOptions): Opened;
  fonts(): string[];
  close(): void;

  pages(): PageInfo[];
  spreads(): number[][];
  notes(page: number): string | null;
  svg(page: number, options?: { bleed?: boolean }): string;
  png(page: number, options?: RenderOptions): Uint8Array;
  jpeg(page: number, options?: JpegRenderOptions): Uint8Array;
  blankPages(options?: { dpi?: number; threshold?: number }): number[];
  rgba(page: number, options?: RenderOptions): Pixels;
  pdf(options?: PdfOptions): Uint8Array;
  fingerprint(): string[];
  fontsUsed(): UsedFont[];

  hit(page: number, x: number, y: number): Hit | null;
  rects(id: string): { page: number; rect: Rect }[];
  node(id: string): Json;
  lines(id: string): number;
  locate(page: number, x: number, y: number): { node: string; offset: number } | null;
  position(id: string): { page: number; x: number; y: number } | null;
  layout(pages?: number[]): { page: number; label: string; width: number; height: number; nodes: { id: string; kind: string; rect: Rect }[] }[];
  document(): MatenadarDocument;
  caret(id: string, offset: number, options?: { upstream?: boolean }): Caret | null;
  offsetAt(id: string, page: number, x: number, y: number): number | null;
  selectionRects(id: string, start: number, end: number): { page: number; rect: Rect }[];
  textLines(id: string): TextLine[];
  source(): SourceExport;

  apply(ops: Op | Op[], options?: { part?: "layout" }): Edited;
  setWords(id: string, content: Json[]): Edited;
  insertText(id: string, offset: number, text: string): Edited;
  deleteText(id: string, start: number, end: number): Edited;
  insertBlock(where: { after: string } | { before: string }, block: Json): Edited;
  removeBlock(id: string): Edited;
  splitBlock(id: string, offset: number, newId: string, end?: number): Edited;
  joinBlock(id: string): Joined;
  markText(id: string, start: number, end: number, field: string, value: Json): Edited;
  setFields(id: string, fields: Record<string, Json>, options?: { style?: boolean }): Edited;
  setPicture(id: string, fields: Record<string, Json>): Edited;
  setBlock(id: string, fields: Record<string, Json>): Edited;
  moveFrame(id: string, frame: { x?: Json; y?: Json; w?: Json; h?: Json; rotate?: Json }): Edited;
  breakBefore(id: string, to?: BreakTo): Edited;
  hideOnPage(id: string, hide: string[]): Edited;
  nudge(id: string, lines: -1 | 1): Nudged;
  undo(): Edited;
  redo(): Edited;

  diagnostics(): Issue[];
  check(options?: CheckOptions): Issue[];
  epub(options?: EpubOptions): Uint8Array;
  patch(): Patch;
  rebase(): void;
}

export declare class Matenadar implements MatenadarApi {
  /** Loads the module; defaults to the bundled `matenadar.wasm` when omitted. */
  static load(source?: Response | Promise<Response> | BufferSource | WebAssembly.Module | URL | string): Promise<Matenadar>;
  /**
   * Readies the engine's code for the first document (some 50 ms), for when there is time before
   * it: it then opens up to three times sooner. `MatenadarClient`'s worker does it by itself.
   */
  warmUp(): void;
  assets(doc: MatenadarDocument): { fonts: string[]; files: string[] };
  addFont(data: Bytes): number;
  addFile(path: string, data: Bytes): void;
  addFileMeta(path: string, width: number, height: number, options?: { dpi?: number; hash?: string }): void;
  addFilesMeta(entries: FileMetaEntry[]): { added: number };
  clearFiles(): void;
  open(doc: MatenadarDocument, check?: CheckOptions | false, options?: OpenOptions): Opened;
  fonts(): string[];
  close(): void;
  pages(): PageInfo[];
  spreads(): number[][];
  notes(page: number): string | null;
  svg(page: number, options?: { bleed?: boolean }): string;
  png(page: number, options?: RenderOptions): Uint8Array;
  jpeg(page: number, options?: JpegRenderOptions): Uint8Array;
  blankPages(options?: { dpi?: number; threshold?: number }): number[];
  rgba(page: number, options?: RenderOptions): Pixels;
  pdf(options?: PdfOptions): Uint8Array;
  fingerprint(): string[];
  fontsUsed(): UsedFont[];
  hit(page: number, x: number, y: number): Hit | null;
  rects(id: string): { page: number; rect: Rect }[];
  node(id: string): Json;
  lines(id: string): number;
  locate(page: number, x: number, y: number): { node: string; offset: number } | null;
  position(id: string): { page: number; x: number; y: number } | null;
  layout(pages?: number[]): { page: number; label: string; width: number; height: number; nodes: { id: string; kind: string; rect: Rect }[] }[];
  document(): MatenadarDocument;
  caret(id: string, offset: number, options?: { upstream?: boolean }): Caret | null;
  offsetAt(id: string, page: number, x: number, y: number): number | null;
  selectionRects(id: string, start: number, end: number): { page: number; rect: Rect }[];
  textLines(id: string): TextLine[];
  source(): SourceExport;
  apply(ops: Op | Op[], options?: { part?: "layout" }): Edited;
  setWords(id: string, content: Json[]): Edited;
  insertText(id: string, offset: number, text: string): Edited;
  deleteText(id: string, start: number, end: number): Edited;
  insertBlock(where: { after: string } | { before: string }, block: Json): Edited;
  removeBlock(id: string): Edited;
  splitBlock(id: string, offset: number, newId: string, end?: number): Edited;
  joinBlock(id: string): Joined;
  markText(id: string, start: number, end: number, field: string, value: Json): Edited;
  setFields(id: string, fields: Record<string, Json>, options?: { style?: boolean }): Edited;
  setPicture(id: string, fields: Record<string, Json>): Edited;
  setBlock(id: string, fields: Record<string, Json>): Edited;
  moveFrame(id: string, frame: { x?: Json; y?: Json; w?: Json; h?: Json; rotate?: Json }): Edited;
  breakBefore(id: string, to?: BreakTo): Edited;
  hideOnPage(id: string, hide: string[]): Edited;
  nudge(id: string, lines: -1 | 1): Nudged;
  undo(): Edited;
  redo(): Edited;
  diagnostics(): Issue[];
  check(options?: CheckOptions): Issue[];
  epub(options?: EpubOptions): Uint8Array;
  patch(): Patch;
  rebase(): void;
  /** Fonts from folders (Node), files, URLs or bytes; returns the faces added. */
  addFonts(...sources: (Source | Source[])[]): Promise<number>;
  /** Opens a document with its font folders and pictures read under `root` (a folder in Node, a base URL), and more `fonts`. */
  openFrom(doc: MatenadarDocument, options?: { root?: string | URL; fonts?: Source[]; check?: CheckOptions }): Promise<Opened & { missing: string[] }>;
  /** The module's memory in bytes (its peak: it only grows). */
  memory(): number;
}

/** Every method of MatenadarApi as a promise, run in a worker. */
export type Async<T> = { [K in keyof T]: T[K] extends (...args: infer A) => infer R ? (...args: A) => Promise<R> : never };

export declare class MatenadarClient {
  /**
   * Starts the worker and loads the engine.
   * - `base`: folder with `worker.js` and `matenadar.wasm` (defaults to this module's folder).
   * - `wasm`: override URL for `matenadar.wasm` (e.g. jsDelivr CDN) while keeping `worker.js` same-origin.
   * - `worker`: pre-constructed Worker instance.
   */
  static start(options?: { base?: string | URL; wasm?: string | URL; worker?: Worker }): Promise<MatenadarClient & Async<MatenadarApi & { memory(): number }>>;
  call(method: keyof MatenadarApi | "memory", args?: unknown[]): Promise<unknown>;
  terminate(): void;
}
