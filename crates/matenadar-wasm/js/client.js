// The page's side of the engine: starts worker.js and gives every method
// of Matenadar (matenadar.js) as a promise, in call order.
//
//   import { MatenadarClient } from "@matenadar/wasm/client";
//   const mt = await MatenadarClient.start();
//   // or load the .wasm from a CDN (e.g. jsDelivr) while keeping worker.js same-origin:
//   // const mt = await MatenadarClient.start({ wasm: "https://cdn.jsdelivr.net/npm/@matenadar/wasm@0.3.0/dist/matenadar.wasm" });
//   await mt.addFont(await (await fetch(url)).arrayBuffer());
//   const { pages } = await mt.open(doc);
//   const svg = await mt.svg(1);

const METHODS = [
  "assets", "addFont", "addFile", "addFileMeta", "addFilesMeta", "clearFiles", "open", "fonts", "close",
  "pages", "spreads", "notes", "svg", "png", "jpeg", "blankPages", "rgba", "pdf", "fingerprint", "fontsUsed",
  "hit", "rects", "node", "lines", "locate", "position", "layout", "document",
  "caret", "offsetAt", "selectionRects", "textLines", "source",
  "apply", "setWords", "insertText", "deleteText", "insertBlock", "removeBlock",
  "splitBlock", "joinBlock", "markText",
  "setFields", "setPicture", "setBlock", "moveFrame", "breakBefore", "hideOnPage", "nudge", "undo", "redo",
  "diagnostics", "check", "epub", "memory", "patch", "rebase",
];

export class MatenadarClient {
  #worker;
  #next = 1;
  #waiting = new Map();

  /** Starts the worker and loads the engine into it. */
  static async start({ base, wasm, worker } = {}) {
    const root = base != null
      ? new URL(base, typeof location === "undefined" ? import.meta.url : location.href)
      : new URL("./", import.meta.url);
    const w = worker ?? new Worker(new URL("worker.js", root), { type: "module" });
    const wasmUrl = wasm != null
      ? new URL(wasm, typeof location === "undefined" ? root : location.href).href
      : new URL("matenadar.wasm", root).href;
    const client = new MatenadarClient(w);
    await client.call("load", [wasmUrl]);
    return client;
  }

  constructor(worker) {
    this.#worker = worker;
    worker.onmessage = (event) => {
      const { id, result, error, fatal } = event.data;
      const pending = this.#waiting.get(id);
      if (!pending) return;
      this.#waiting.delete(id);
      if (error !== undefined) {
        const err = new Error(error);
        if (fatal) err.fatal = true;
        pending.reject(err);
      } else {
        pending.resolve(result);
      }
    };
    worker.onerror = (event) => {
      const error = new Error(event.message || "the engine's worker failed");
      for (const pending of this.#waiting.values()) pending.reject(error);
      this.#waiting.clear();
    };
  }

  /** Calls a method by name. Byte arguments (fonts, pictures) are transferred when safe, not copied. */
  call(method, args = []) {
    const id = this.#next++;
    const transferSet = new Set();
    for (const a of args) {
      if (a instanceof ArrayBuffer) {
        transferSet.add(a);
      } else if (ArrayBuffer.isView(a) && a.byteOffset === 0 && a.byteLength === a.buffer.byteLength) {
        transferSet.add(a.buffer);
      }
    }
    const transfer = [...transferSet];
    return new Promise((resolve, reject) => {
      this.#waiting.set(id, { resolve, reject });
      this.#worker.postMessage({ id, method, args }, transfer);
    });
  }

  terminate() {
    this.#worker.terminate();
    const error = new Error("the engine's worker was terminated");
    for (const pending of this.#waiting.values()) pending.reject(error);
    this.#waiting.clear();
  }
}

for (const name of METHODS) {
  MatenadarClient.prototype[name] = function (...args) {
    return this.call(name, args);
  };
}
