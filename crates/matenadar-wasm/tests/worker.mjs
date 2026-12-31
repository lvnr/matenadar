// Runs the client against its worker as a page does: the scripts and the module
// of a build come over HTTP, the worker is a thread. `scripts/wasm.sh --test`
// runs it.
//
//   node crates/matenadar-wasm/tests/worker.mjs dist FONT.otf…

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import { basename, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { Worker as Thread } from "node:worker_threads";

const [dist, ...fontFiles] = process.argv.slice(2);
assert.ok(dist && fontFiles.length, "usage: worker.mjs DIST FONT…");
const file = (name) => resolve(dist, name);

const asked = [];
const server = createServer((request, response) => {
  const name = basename(request.url);
  asked.push(name);
  if (name !== "matenadar.wasm") return response.writeHead(404).end();
  response.writeHead(200, { "content-type": "application/wasm" }).end(readFileSync(file(name)));
});
await new Promise((ready) => server.listen(0, "127.0.0.1", ready));
const base = `http://127.0.0.1:${server.address().port}/`;

// A browser's worker, as far as the engine's needs one.
globalThis.Worker = class {
  #thread;

  constructor(url, { type }) {
    assert.equal(type, "module");
    assert.equal(new URL(url).origin, new URL(base).origin);
    const script = `
      import { parentPort } from "node:worker_threads";
      globalThis.self = globalThis;
      globalThis.postMessage = (message, transfer) => parentPort.postMessage(message, transfer);
      await import(${JSON.stringify(pathToFileURL(file(basename(String(url)))).href)});
      parentPort.on("message", (data) => self.onmessage({ data }));`;
    this.#thread = new Thread(new URL(`data:text/javascript,${encodeURIComponent(script)}`));
    this.#thread.on("message", (data) => this.onmessage({ data }));
    this.#thread.on("error", (error) => this.onerror(error));
  }

  postMessage(message, transfer) {
    this.#thread.postMessage(message, transfer);
  }

  terminate() {
    this.#thread.terminate();
  }
};

assert.doesNotMatch(readFileSync(file("worker.js"), "utf8"), /^\s*(import|export)\b|\bimport\s*\(/m, "the worker is one file");

const { MatenadarClient } = await import(pathToFileURL(file("client.js")).href);
const { Matenadar } = await import(pathToFileURL(file("matenadar.js")).href);
const mt = await MatenadarClient.start({ base });
assert.deepEqual(asked, ["matenadar.wasm"]);

// Left alone, the engine warms up, which takes some memory.
const cold = (await Matenadar.load(readFileSync(file("matenadar.wasm")))).memory();
for (let tries = 0; (await mt.memory()) === cold; tries++) {
  assert.ok(tries < 500, "the engine warms up by itself");
  await new Promise((later) => setTimeout(later, 10));
}

await assert.rejects(mt.svg(1), /open a document first/);
await assert.rejects(mt.call("nothing"), /no method "nothing"/);
await assert.rejects(mt.addFont(() => {}), /could not be cloned/);

const faces = await Promise.all(fontFiles.map((font) => mt.addFont(new Uint8Array(readFileSync(font)))));
assert.ok(faces.every((n) => n >= 1));
const [family] = await mt.fonts();
const doc = {
  matenadar: "1",
  meta: { title: "In a worker" },
  design: {
    base: { font: family, size: 11, line_height: 1.4 },
    masters: { page: { width: "5in", height: "8in", margins: { top: 54, bottom: 54, inside: 54, outside: 54 } } },
  },
  content: [{ type: "section", id: "s1", master: "page", flow: [{ type: "p", id: "p1", text: "The page stays free while the engine works." }] }],
};
const opened = await mt.open(doc);
assert.equal(opened.pages, 1);
assert.deepEqual(opened.problems, []);
const [svg, { width, height, data }, png] = await Promise.all([mt.svg(1), mt.rgba(1), mt.png(1)]);
assert.match(svg, /^<svg/);
assert.deepEqual([width, height, data.length], [360, 576, 360 * 576 * 4]);
assert.equal(String.fromCharCode(...png.subarray(1, 4)), "PNG");

// One with everything at hand gets the same from an engine that had no time to warm up.
const hurried = await MatenadarClient.start({ base });
for (const font of fontFiles) hurried.addFont(new Uint8Array(readFileSync(font)));
assert.deepEqual(await Promise.all([hurried.open(doc), hurried.svg(1), hurried.fingerprint()]), [opened, svg, await mt.fingerprint()]);
hurried.terminate();

await mt.insertText("p1", 0, "Look: ");
assert.equal((await mt.node("p1")).text, "Look: The page stays free while the engine works.");
mt.terminate();

// What can't be loaded says why.
await assert.rejects(MatenadarClient.start({ base, wasm: `${base}missing.wasm` }), /missing\.wasm: 404/);

server.close();
console.log("client and worker ok");
process.exit(0);
