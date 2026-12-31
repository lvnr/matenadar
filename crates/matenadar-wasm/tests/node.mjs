// Runs the WebAssembly build in Node: gives it a font and a picture, lays a
// document out, edits it and renders it. `scripts/wasm.sh --test` runs it.
//
//   node crates/matenadar-wasm/tests/node.mjs dist/matenadar.wasm FONT.otf…
//
// With MATENADAR_BIN set to the command line's binary, it also checks that
// the binary lays the edited document out to the same pages.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { Matenadar } from "../js/matenadar.js";

const here = dirname(fileURLToPath(import.meta.url));
const [wasm, ...fontFiles] = process.argv.slice(2);
assert.ok(wasm && fontFiles.length, "usage: node.mjs MODULE.wasm FONT…");

const mt = await Matenadar.load(readFileSync(wasm));
mt.warmUp();
for (const font of fontFiles) assert.ok(mt.addFont(readFileSync(font)) >= 1, "the font has a face");
const family = mt.fonts()[0];
mt.addFile("images/black.png", readFileSync(join(here, "../../matenadar-typst/tests/black.png")));

assert.throws(() => mt.svg(1), /open a document first/);

const doc = {
  matenadar: "1",
  meta: { title: "In the browser" },
  design: {
    base: { font: family, size: 11, line_height: 1.4 },
    masters: { page: { width: "5in", height: "8in", margins: { top: 54, bottom: 54, inside: 54, outside: 54 } } },
  },
  content: [
    {
      type: "section",
      id: "s1",
      master: "page",
      flow: [
        { type: "h", id: "h1", level: 1, text: "A page laid out in WebAssembly" },
        { type: "p", id: "p1", text: "The engine runs where the editor does, with no server between them." },
      ],
    },
    {
      type: "page",
      id: "plate",
      master: "page",
      elements: [
        { type: "image", id: "ph", src: "images/black.png", x: 72, y: 72, w: 72, h: 72, fit: "stretch", opacity: 0.5 },
        { type: "qr", id: "code", data: "https://example.com", x: 72, y: 180, w: 72, h: 72 },
      ],
    },
  ],
};

const opened = mt.open(doc);
assert.equal(opened.pages, 2);
assert.deepEqual(opened.problems, []);

// Warming up is for before a document: it leaves an open one alone.
const laidOut = mt.fingerprint();
const held = mt.memory();
mt.warmUp();
assert.deepEqual([mt.fingerprint(), mt.memory()], [laidOut, held]);

const svg = mt.svg(1);
assert.match(svg, /^<svg/);
assert.ok(svg.length > 1000);

const png = mt.png(2, { dpi: 72 });
assert.deepEqual([...png.slice(0, 4)], [0x89, 0x50, 0x4e, 0x47]);

const pdf = mt.pdf();
assert.equal(new TextDecoder().decode(pdf.slice(0, 5)), "%PDF-");

const at = mt.position("p1");
assert.equal(at.page, 1);
const hit = mt.locate(1, at.x + 20, at.y + 6);
assert.equal(hit?.node, "p1");

const change = mt.apply([{ op: "insert-text", id: "p1", offset: 0, text: "Today " }]);
assert.deepEqual(change.changed_pages, [1]);
assert.ok(change.can_undo && !change.can_redo);
assert.match(JSON.stringify(mt.document()), /Today The engine/);

const report = mt.layout([1]);
assert.equal(report.length, 1);
assert.ok(JSON.stringify(report).includes("p1"));

const issues = mt.check({ min_ppi: 300 });
assert.ok(Array.isArray(issues));
assert.ok(issues.some((i) => JSON.stringify(i).includes("ph")), "an 8-pixel picture an inch wide is too coarse for print");

assert.throws(() => mt.apply([{ op: "insert-text", id: "nope", offset: 0, text: "x" }]));
assert.equal(mt.open(doc).pages, 2, "a failed operation leaves the engine usable");

// Composition moves keep their words, but belong in the saved layout patch.
mt.apply([
  { op: "insert", id: "s1", field: "flow", index: 0, value: { type: "canvas", id: "card", h: 140, elements: [{ type: "text", id: "card-words", x: 12, y: 12, w: 220, blocks: [] }] } },
  { op: "move", id: "p1", to: { id: "card-words" }, field: "blocks" },
], { part: "layout" });
const composed = mt.fingerprint();
const composedPatch = mt.patch();
assert.equal(composedPatch.words.length, 0);
assert.equal(composedPatch.layout.length, 2);
mt.undo();
assert.equal(mt.patch().layout.length, 0);
mt.redo();
assert.deepEqual(mt.fingerprint(), composed);
mt.open(doc);
mt.apply(composedPatch.layout);
assert.deepEqual(mt.fingerprint(), composed);
mt.open(doc);

// ---- The page editor ----

const pages = mt.pages();
assert.equal(pages.length, 2);
assert.equal(pages[0].side, "recto");
assert.deepEqual(pages[0].trim, { w: 360, h: 576 });
assert.equal(pages[0].margins.inside, 54);
assert.deepEqual(mt.spreads(), [[1], [2]]);

const px = mt.rgba(2, { scale: 1 });
assert.equal(px.width, 360);
assert.equal(px.data.length, 360 * 576 * 4);

const p1 = mt.position("p1");
const hit1 = mt.hit(1, p1.x + 20, p1.y + 6);
assert.equal(hit1.id, "p1");
assert.ok(hit1.offset >= 0);
assert.equal(mt.hit(2, 108, 108).id, "ph");

const before = mt.fingerprint();
const spaced = mt.setBlock("p1", { space_before: "36pt", align: "center" });
assert.deepEqual(spaced.changed_pages, [1]);
assert.ok(spaced.can_undo);
assert.equal(mt.node("p1").set.align, "center");
const undone = mt.undo();
assert.ok(undone.can_redo);
assert.deepEqual(mt.fingerprint(), before, "undo restores the pages");
mt.redo();

mt.setWords("p1", ["New words for ", { text: "the first", em: true }, " paragraph."]);
assert.match(JSON.stringify(mt.node("p1").content), /the first/);
mt.setPicture("ph", { crop: { x: 0.25, w: 0.5 }, fit: "cover" });
mt.hideOnPage("p1", ["folio-none"]);
mt.breakBefore("p1", "recto");
assert.equal(mt.position("p1").page % 2, 1);

const patch = mt.patch();
assert.deepEqual(patch.words.map((op) => `${op.op} ${op.path}`), ["unset /text", "set /content"]);
assert.deepEqual(patch.touched, ["p1"]);
assert.deepEqual(patch.layout.map((op) => `${op.op} ${op.path ?? ""}`.trim()), [
  "set /set/space_before",
  "set /set/align",
  "set /crop",
  "set /fit",
  "set /on_page/p1",
  "insert",
]);
assert.ok(Array.isArray(mt.diagnostics()));
assert.ok(mt.fontsUsed().some((f) => f.family === family && f.pages.includes(1)));

// ---- Words on the page ----

const c0 = mt.caret("p1", 0);
assert.equal(c0.page, mt.position("p1").page);
assert.ok(c0.h > 5);
const c4 = mt.caret("p1", 4);
assert.ok(c4.x > c0.x && c4.y === c0.y, "further into the words, further right");
assert.equal(mt.offsetAt("p1", c4.page, c4.x + 0.01, c4.y + c4.h / 2), 4);
assert.equal(mt.textLines("p1").length, mt.lines("p1"));
assert.equal(mt.selectionRects("p1", 0, 3).length, 1);
const words = mt.node("p1").content;
assert.ok(mt.splitBlock("p1", 4, "p1b").can_undo);
assert.equal(mt.node("p1").text, "New ");
const joined = mt.joinBlock("p1b");
assert.deepEqual([joined.into, joined.offset], ["p1", 4]);
assert.deepEqual(mt.node("p1").content, words, "split and joined, the words are as they were");
mt.markText("p1", 0, 3, "strong", true);
assert.deepEqual(mt.node("p1").content[0], { text: "New", strong: true });
const source = mt.source();
assert.ok(source.prelude > 1000 && source.text.length > source.prelude);
const p1node = source.nodes.find((n) => n.id === "p1");
assert.ok(p1node && source.text.slice(p1node.start, p1node.end).includes("<p1>"), "the source map finds p1 in the program");

// ---- Memory ----

// A long edit costs no more memory than a short one: what the layout keeps
// from earlier versions of the document ages out. (WebAssembly memory never
// shrinks, so a leak here only grows until the page is closed.)
{
  const { instance } = await WebAssembly.instantiate(readFileSync(wasm), {});
  const fresh = new Matenadar(instance.exports);
  for (const font of fontFiles) fresh.addFont(readFileSync(font));
  fresh.addFile("images/black.png", readFileSync(join(here, "../../matenadar-typst/tests/black.png")));
  fresh.open(doc);
  // Each round lays out a version of the words not seen before, then the words as they were.
  const edit = (from, to) => {
    for (let i = from; i < to; i++) {
      const mark = `${i} `;
      fresh.insertText("p1", 0, mark);
      fresh.deleteText("p1", 0, mark.length);
    }
  };
  const mb = () => instance.exports.memory.buffer.byteLength / 1048576;
  edit(0, 100);
  const settled = mb();
  edit(100, 500);
  const grown = mb() - settled;
  assert.ok(grown < 8, `400 more edits grew the engine's memory by ${grown.toFixed(1)} MB (from ${settled.toFixed(0)} MB)`);
  console.log(`memory: ${settled.toFixed(0)} MB after 100 edits, +${grown.toFixed(1)} MB after 400 more`);
}

if (process.env.MATENADAR_BIN) {
  // The same document and edits, laid out by the command line, give the same pages.
  const { execFileSync } = await import("node:child_process");
  const { mkdtempSync, writeFileSync, mkdirSync, copyFileSync } = await import("node:fs");
  const { tmpdir } = await import("node:os");
  const dir = mkdtempSync(join(tmpdir(), "matenadar-parity-"));
  mkdirSync(join(dir, "images"));
  mkdirSync(join(dir, "fonts"));
  copyFileSync(join(here, "../../matenadar-typst/tests/black.png"), join(dir, "images/black.png"));
  // Only the fonts the browser has (the command line also has Typst's own faces).
  fontFiles.forEach((font, i) => copyFileSync(font, join(dir, `fonts/font-${i}.otf`)));
  writeFileSync(join(dir, "doc.json"), JSON.stringify(mt.document()));
  const out = JSON.parse(execFileSync(process.env.MATENADAR_BIN, ["fingerprint", join(dir, "doc.json"), "--root", dir, "--fonts", join(dir, "fonts"), "--no-system-fonts"], { encoding: "utf8" }));
  assert.deepEqual(out.fingerprints, mt.fingerprint(), "the command line lays out the same pages");
  console.log("parity: the command line's fingerprints match");
}

// ---- v0.3: row/grid/rule, barcode, chart, notes, presets, PDF/A-3b + Factur-X ----
{
  const v3Doc = {
    matenadar: "1",
    meta: { title: "v0.3 WASM Check", lang: "en-US" },
    design: {
      base: { font: family, size: 10, line_height: 1.35 },
      masters: {
        slide: { preset: "16:9", margins: { top: 36, bottom: 36, inside: 42, outside: 42 } },
      },
    },
    content: [
      {
        type: "section",
        id: "v3-s1",
        master: "slide",
        notes: "Speaker note for slide one.",
        flow: [
          {
            type: "row",
            id: "v3-row",
            columns: ["1fr", "220pt"],
            gutter: 16,
            cells: [
              {
                id: "v3-c1",
                blocks: [
                  {
                    type: "chart",
                    id: "v3-chart",
                    kind: "bar",
                    w: 500,
                    h: 160,
                    title: "Revenue",
                    labels: ["Q1", "Q2", "Q3"],
                    series: [{ name: "2026", values: [12, 19, 27] }],
                    show_values: true,
                    value_prefix: "$",
                    value_suffix: "k",
                  },
                ],
              },
              {
                id: "v3-c2",
                blocks: [
                  { type: "barcode", id: "v3-bc", data: "978-0-306-40615-7", format: "isbn13", w: 180, h: 60 },
                  { type: "rule", id: "v3-rule", space_before: 8, space_after: 8 },
                  { type: "p", id: "v3-p", text: "Ready for export." },
                ],
              },
            ],
          },
        ],
      },
    ],
  };
  const v3Open = mt.open(v3Doc);
  assert.equal(v3Open.pages, 1);
  assert.deepEqual(v3Open.problems, []);
  const v3Pages = mt.pages();
  assert.equal(v3Pages[0].trim.w, 960);
  assert.equal(v3Pages[0].trim.h, 540);
  assert.equal(v3Pages[0].notes, "Speaker note for slide one.");
  assert.equal(mt.notes(1), "Speaker note for slide one.");
  assert.ok(!mt.svg(1).includes("Speaker note for slide one."));

  const xml = `<?xml version="1.0" encoding="UTF-8"?><rsm:CrossIndustryInvoice xmlns:rsm="urn:un:unece:uncefact:data:standard:CrossIndustryInvoice:100"/>`;
  const pdfA3 = mt.pdf({
    standard: "a-3b",
    tagged: true,
    max_ppi: 150,
    attachments: [{ name: "factur-x.xml", data: xml, mime: "text/xml", relationship: "data", description: "Factur-X" }],
  });
  const latin1 = Buffer.from(pdfA3).toString("latin1");
  assert.ok(latin1.startsWith("%PDF-"));
  assert.ok(latin1.includes("/EmbeddedFiles"), "WASM PDF/A-3b has /EmbeddedFiles");
  assert.ok(latin1.includes("/AF"), "WASM PDF/A-3b has /AF");
  assert.ok(latin1.includes("/AFRelationship/Data") || latin1.includes("/AFRelationship /Data"), "WASM PDF/A-3b has /AFRelationship /Data");
  assert.ok(latin1.includes("factur-x.xml"), "WASM PDF/A-3b embeds factur-x.xml");

  if (process.env.MATENADAR_BIN) {
    const { execFileSync } = await import("node:child_process");
    const { mkdtempSync, writeFileSync, mkdirSync, copyFileSync } = await import("node:fs");
    const { tmpdir } = await import("node:os");
    const dir = mkdtempSync(join(tmpdir(), "matenadar-v3-parity-"));
    mkdirSync(join(dir, "fonts"));
    fontFiles.forEach((font, i) => copyFileSync(font, join(dir, `fonts/font-${i}.otf`)));
    writeFileSync(join(dir, "doc.json"), JSON.stringify(v3Doc));
    const out = JSON.parse(execFileSync(process.env.MATENADAR_BIN, ["fingerprint", join(dir, "doc.json"), "--root", dir, "--fonts", join(dir, "fonts"), "--no-system-fonts"], { encoding: "utf8" }));
    assert.deepEqual(out.fingerprints, mt.fingerprint(), "v0.3 row/chart/barcode/rule fingerprints match between native and WASM");
    console.log("parity: v0.3 primitives match native CLI bit-for-bit");
  }
}

// ---- v0.6: soft shadows, blend modes, backdrop blur, masks, spot separations, safe_insets & overlaps ----
{
  const v6Doc = {
    matenadar: "1",
    meta: { title: "v0.6 WASM Compositing & Visuals" },
    design: {
      base: { font: family, size: 12, line_height: 1.3 },
      spots: {
        gold: { name: "FOIL_GOLD", fallback: "#c9a24b" },
        dieline: { name: null, fallback: "#ff00ff" },
      },
      masters: {
        poster: { width: 400, height: 500, margins: { top: 30, bottom: 30, inside: 30, outside: 30 } },
      },
    },
    content: [
      {
        type: "page",
        id: "v6-p1",
        master: "poster",
        elements: [
          {
            type: "rect",
            id: "v6-bg",
            x: 0,
            y: 0,
            w: 400,
            h: 500,
            fill: { gradient: "linear", angle: 135, stops: [["#1b1448", 0], ["#c84e89", 1]] },
          },
          {
            type: "image",
            id: "v6-masked-img",
            src: "images/black.png",
            x: 36,
            y: 40,
            w: 120,
            h: 120,
            fit: "cover",
            mask: { feather: 12, shape: "ellipse" },
          },
          {
            type: "path",
            id: "v6-path",
            x: 180,
            y: 40,
            w: 180,
            h: 120,
            d: "M 0 0 L 180 0 L 180 100 Q 90 120 0 100 Z",
            viewbox: [0, 0, 180, 120],
            fill: { gradient: "linear", angle: 45, stops: [["#ffd166", 0], ["#ef476f", 1]] },
            stroke: { width: 1.5, color: "gold" },
            shadow: { dx: 0, dy: 8, blur: 14, color: "#00000055" },
          },
          {
            type: "rect",
            id: "v6-text-mask",
            x: 36,
            y: 185,
            w: 328,
            h: 72,
            fill: { gradient: "linear", angle: 0, stops: [["#ffe066", 0], ["#ff6b6b", 1]] },
            clip: { type: "text", text: "MATENADAR", size: 46, align: "center", valign: "middle" },
          },
          {
            type: "group",
            id: "v6-glass",
            x: 36,
            y: 280,
            w: 328,
            h: 130,
            radius: 16,
            fill: "#ffffff26",
            stroke: { width: 1, color: "#ffffff66" },
            backdrop_blur: 14,
            shadow: { dx: 0, dy: 10, blur: 18, color: "#00000066" },
            children: [
              {
                type: "ellipse",
                id: "v6-blend-circle",
                x: 20,
                y: 20,
                w: 90,
                h: 90,
                fill: "#4cc9f0",
                blend: "multiply",
              },
              {
                type: "text",
                id: "v6-title",
                x: 125,
                y: 24,
                w: 185,
                blocks: [{ type: "p", id: "v6-tp1", text: "Gold foil separation", set: { color: "gold@80%" } }],
              },
              {
                type: "text",
                id: "v6-overlap",
                x: 125,
                y: 28,
                w: 185,
                blocks: [{ type: "p", id: "v6-tp2", text: "Overlapping text box", set: { color: "#ffffff" } }],
              },
            ],
          },
          {
            type: "rect",
            id: "v6-dieline",
            x: 16,
            y: 16,
            w: 368,
            h: 468,
            stroke: { width: 0.75, color: "dieline", dash: [4, 4] },
          },
          {
            type: "text",
            id: "v6-edge-text",
            x: 10,
            y: 440,
            w: 160,
            blocks: [{ type: "p", id: "v6-edge-p", text: "Too close to bottom safe inset", set: { color: "#ffffff" } }],
          },
        ],
      },
    ],
  };

  const v6Open = mt.open(v6Doc);
  assert.equal(v6Open.pages, 1);
  assert.deepEqual(v6Open.problems, []);

  // PNG & RGBA compositing work in WASM.
  const v6Png = mt.png(1, { dpi: 96 });
  assert.deepEqual([...v6Png.slice(0, 4)], [0x89, 0x50, 0x4e, 0x47]);
  const v6Rgba = mt.rgba(1, { scale: 1 });
  assert.equal(v6Rgba.width, 400);
  assert.equal(v6Rgba.height, 500);

  // SVG carries mix-blend-mode and backdrop-filter.
  const v6Svg = mt.svg(1);
  assert.ok(v6Svg.includes("mix-blend-mode:multiply"), "WASM SVG includes mix-blend-mode:multiply");
  assert.ok(v6Svg.includes("backdrop-filter:blur("), "WASM SVG includes backdrop-filter");

  // PDF carries native /BM/Multiply, /Separation, /FOIL_GOLD, /None, and /SMask.
  const v6Pdf = mt.pdf();
  const v6PdfText = Buffer.from(v6Pdf).toString("latin1");
  assert.ok(v6PdfText.startsWith("%PDF-"));
  assert.ok(v6PdfText.includes("/BM/Multiply") || v6PdfText.includes("/BM /Multiply"), "WASM PDF has /BM /Multiply");
  assert.ok(v6PdfText.includes("/Separation"), "WASM PDF has /Separation");
  assert.ok(v6PdfText.includes("/FOIL_GOLD"), "WASM PDF has /FOIL_GOLD");
  assert.ok(v6PdfText.includes("/SMask"), "WASM PDF has /SMask");

  // Preflight asymmetric safe_insets + check_overlaps (including inside a shadowed glass group).
  const v6Issues = mt.check({
    safe_insets: { top: 20, right: 20, bottom: 90, left: 20 },
    check_overlaps: true,
  });
  assert.ok(
    v6Issues.some((i) => i.code === "text-in-margin" && i.node === "v6-edge-text"),
    `expected text-in-margin issue for v6-edge-text, got ${JSON.stringify(v6Issues)}`
  );
  assert.ok(
    v6Issues.some((i) => i.code === "overlap" && i.message.includes("v6-title") && i.message.includes("v6-overlap")),
    `expected overlap issue for v6-title & v6-overlap inside shadowed group, got ${JSON.stringify(v6Issues)}`
  );

  // Native CLI <-> WASM bit-for-bit fingerprint parity on v0.6 features.
  if (process.env.MATENADAR_BIN) {
    const { execFileSync } = await import("node:child_process");
    const { mkdtempSync, writeFileSync, mkdirSync, copyFileSync } = await import("node:fs");
    const { tmpdir } = await import("node:os");
    const dir = mkdtempSync(join(tmpdir(), "matenadar-v6-parity-"));
    mkdirSync(join(dir, "images"));
    mkdirSync(join(dir, "fonts"));
    copyFileSync(join(here, "../../matenadar-typst/tests/black.png"), join(dir, "images/black.png"));
    fontFiles.forEach((font, i) => copyFileSync(font, join(dir, `fonts/font-${i}.otf`)));
    writeFileSync(join(dir, "doc.json"), JSON.stringify(v6Doc));
    const out = JSON.parse(execFileSync(process.env.MATENADAR_BIN, ["fingerprint", join(dir, "doc.json"), "--root", dir, "--fonts", join(dir, "fonts"), "--no-system-fonts"], { encoding: "utf8" }));
    assert.deepEqual(out.fingerprints, mt.fingerprint(), "v0.6 compositing/shadow/mask/spot fingerprints match between native and WASM");
    console.log("parity: v0.6 visuals & compositing match native CLI bit-for-bit");
  }
}

console.log(`ok: ${opened.pages} pages, svg ${svg.length} chars, pdf ${pdf.length} bytes`);
