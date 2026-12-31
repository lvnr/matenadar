// The engine in a worker, so layout never blocks the page. client.js
// starts it and forwards calls: {id, method, args} in, {id, result} or
// {id, error} out. Bytes travel as transferred buffers. Between loading and
// the first document, while the page gets its fonts, the engine warms up.

import { Matenadar } from "./matenadar.browser.js";

/** How long to let what the page has ready go first, in ms. */
const PATIENCE = 5;

let mt = null;

self.onmessage = async (event) => {
  const { id, method, args = [] } = event.data;
  try {
    if (method === "load") {
      mt = await Matenadar.load(args[0]);
      self.postMessage({ id, result: true });
      setTimeout(() => {
        try {
          mt.warmUp();
        } catch {
          // Nobody asked for it: if the engine is at fault, the page's own calls will say so.
        }
      }, PATIENCE);
      return;
    }
    if (!mt) throw new Error("the engine is still loading");
    if (method.startsWith("#") || typeof mt[method] !== "function") throw new Error(`no method "${method}"`);
    const result = await mt[method](...args);
    self.postMessage({ id, result }, transferables(result));
  } catch (error) {
    self.postMessage({ id, error: String(error?.message ?? error), ...(error instanceof WebAssembly.RuntimeError ? { fatal: true } : {}) });
  }
};

function transferables(result) {
  if (result instanceof Uint8Array) return [result.buffer];
  if (result && result.data instanceof Uint8ClampedArray) return [result.data.buffer];
  return [];
}
