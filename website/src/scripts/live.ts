/**
 * Edit live: the engine itself, in this page. Asked for the first time, it
 * loads matenadar's WebAssembly build into a worker (from jsDelivr: about
 * 7 MB over the wire, 24 MB once unpacked, kept by the browser for next
 * time), then the example's faces and pictures. From then on the JSON panel
 * takes typing, and every change sets the page again in the browser, drawn
 * over the engine's render beside it; boxes, lines and the run line follow.
 * The first setting checks itself: the page's fingerprint against the one
 * the command line gave when the site was built.
 *
 * The worker is the package's own (dist/worker.js), started from a module
 * that imports it, so the page needs nothing of the engine until asked.
 */
import { jsonLines } from '../lib/json-lines';

const VERSION = '0.3.0';
const CDN = `https://cdn.jsdelivr.net/npm/@matenadar/wasm@${VERSION}/dist/`;
/** The module's size unpacked: what the download is measured against. */
const WASM_BYTES = 24_643_187;

type Pixels = { width: number; height: number; data: Uint8ClampedArray };
type PageInfo = { page: number; trim: { w: number; h: number }; bleed: { top: number; right: number; bottom: number; left: number } };
type Report = { page: number; width: number; height: number; nodes: { id: string; kind: string; rect: { x0: number; y0: number; x1: number; y1: number } }[] }[];

/** The page's side of the worker: calls by name, answers by id, bytes transferred. */
class Engine {
	#next = 1;
	#waiting = new Map<number, { ok: (v: unknown) => void; fail: (e: Error) => void }>();
	constructor(private worker: Worker) {
		worker.onmessage = (e) => {
			const { id, result, error } = e.data;
			const w = this.#waiting.get(id);
			if (!w) return;
			this.#waiting.delete(id);
			if (error !== undefined) w.fail(new Error(error));
			else w.ok(result);
		};
		worker.onerror = (e) => {
			for (const w of this.#waiting.values()) w.fail(new Error(e.message || 'the engine stopped'));
			this.#waiting.clear();
		};
	}
	call<T = unknown>(method: string, args: unknown[] = [], transfer: Transferable[] = []): Promise<T> {
		const id = this.#next++;
		return new Promise<T>((ok, fail) => {
			this.#waiting.set(id, { ok: ok as (v: unknown) => void, fail });
			this.worker.postMessage({ id, method, args }, transfer);
		});
	}
}

let engine: Promise<Engine> | null = null;
const fonts = new Set<string>();
const listeners = new Set<(f: number) => void>();

function load(progress: (f: number) => void): Promise<Engine> {
	listeners.add(progress);
	return (engine ??= (async () => {
		const tell = (f: number) => listeners.forEach((l) => l(f));
		const boot = URL.createObjectURL(new Blob([`import ${JSON.stringify(CDN + 'worker.js')};`], { type: 'text/javascript' }));
		const worker = new Worker(boot, { type: 'module' });
		// Fetched here rather than in the worker, so the download can be shown.
		const res = await fetch(CDN + 'matenadar.wasm');
		if (!res.ok || !res.body) throw new Error(`the engine could not be fetched (${res.status})`);
		const reader = res.body.getReader();
		const parts: Uint8Array[] = [];
		let got = 0;
		for (;;) {
			const { done, value } = await reader.read();
			if (done) break;
			parts.push(value);
			got += value.length;
			tell(Math.min(0.97, got / WASM_BYTES));
		}
		const wasm = URL.createObjectURL(new Blob(parts as BlobPart[], { type: 'application/wasm' }));
		const e = new Engine(worker);
		await e.call('load', [wasm]);
		URL.revokeObjectURL(wasm);
		URL.revokeObjectURL(boot);
		tell(1);
		return e;
	})().catch((err) => {
		engine = null;
		throw err;
	}));
}

async function bytes(url: string) {
	const r = await fetch(url);
	if (!r.ok) throw new Error(`${url}: ${r.status}`);
	return r.arrayBuffer();
}

/** The ids of placed elements: the boxes worth pointing at (as the render script picks them). */
function elementIds(doc: { content?: { elements?: { id?: string }[]; left?: { elements?: { id?: string }[] }; right?: { elements?: { id?: string }[] } }[] }) {
	const ids = new Set<string>();
	for (const item of doc.content ?? []) {
		for (const els of [item.elements, item.left?.elements, item.right?.elements]) for (const e of els ?? []) if (e?.id) ids.add(e.id);
	}
	return ids;
}

interface Live {
	item: HTMLElement;
	original: string;
	edit: HTMLTextAreaElement;
	code: HTMLElement;
	pre: HTMLElement;
	out: HTMLElement | null;
	outText: string;
	label: HTMLElement | null;
	button: HTMLButtonElement;
	reset: HTMLButtonElement;
	timer: number;
	busy: boolean;
	again: boolean;
	checked: boolean;
	ids: Set<string>;
}

const lives = new WeakMap<HTMLElement, Live>();

function status(L: Live, text: string, kind: 'ok' | 'busy' | 'error' = 'ok') {
	if (!L.out) return;
	L.out.textContent = text;
	L.out.dataset.state = kind;
}

/** The JSON shown again, highlighted, from what is in the editor. */
function paint(L: Live) {
	const text = L.edit.value;
	try {
		L.ids = elementIds(JSON.parse(text));
	} catch {
		// Keep the last good ids while the JSON is half typed.
	}
	L.code.innerHTML = jsonLines(text, L.ids)
		.map((l) => `<span class="ln"${l.id ? ` data-id="${l.id.replace(/"/g, '&quot;')}"` : ''}>${l.html}\n</span>`)
		.join('');
	L.item.dispatchEvent(new Event('ex:lines'));
}

/** Sets the page again from the editor, and draws it over the render. */
async function set(L: Live) {
	if (L.busy) {
		L.again = true;
		return;
	}
	let doc: unknown;
	try {
		doc = JSON.parse(L.edit.value);
	} catch (err) {
		status(L, `JSON: ${(err as Error).message.replace(/^JSON\.parse: /, '')}`, 'error');
		return;
	}
	L.busy = true;
	status(L, 'Setting…', 'busy');
	try {
		const e = await load(() => {});
		const t0 = performance.now();
		const opened = await e.call<{ pages: number; problems: string[] }>('open', [doc]);
		if (opened.problems?.length) throw new Error(opened.problems[0]);
		const infos = await e.call<PageInfo[]>('pages');
		const sheets = [...L.item.querySelectorAll<HTMLElement>('.sheet')];
		const bleed = !!L.item.querySelector('[data-trim]');
		const shown = sheets.map((s) => Number(s.dataset.page)).filter((n) => n <= opened.pages);
		const report = await e.call<Report>('layout', [shown]);
		const dpr = Math.min(2, window.devicePixelRatio || 1);
		for (const sheet of sheets) {
			const n = Number(sheet.dataset.page);
			const info = infos[n - 1];
			if (!info) continue;
			const w = info.trim.w + (bleed ? info.bleed.left + info.bleed.right : 0);
			// Drawn at the sheet's size on screen; a hidden slide at its neighbours'.
			const css = sheet.clientWidth || sheets.find((s) => s.clientWidth)?.clientWidth || 600;
			const scale = Math.min(4, (css * dpr) / w);
			const px = await e.call<Pixels>('rgba', [n, { scale, bleed }]);
			let canvas = sheet.querySelector<HTMLCanvasElement>('.sheet__live');
			if (!canvas) {
				canvas = document.createElement('canvas');
				canvas.className = 'sheet__live';
				canvas.setAttribute('aria-hidden', 'true');
				sheet.querySelector('img')?.after(canvas);
			}
			canvas.width = px.width;
			canvas.height = px.height;
			canvas.getContext('2d')!.putImageData(new ImageData(new Uint8ClampedArray(px.data), px.width, px.height), 0, 0);
			// The layout report's boxes for this page, as the render script writes them.
			const page = report.find((p) => p.page === n);
			const boxes = sheet.querySelector('.sheet__boxes');
			if (page && boxes) {
				const pct = (v: number, of: number) => `${((v / of) * 100).toFixed(3)}%`;
				boxes.innerHTML = page.nodes
					.filter((nd) => L.ids.has(nd.id))
					.map((nd) => {
						const r = nd.rect;
						const fr = [r.x0 / page.width, r.y0 / page.height, r.x1 / page.width, r.y1 / page.height].map((v) => v.toFixed(5)).join(',');
						const id = nd.id.replace(/"/g, '&quot;');
						return `<span class="box" data-id="${id}" data-r="${fr}" style="left:${pct(r.x0, page.width)};top:${pct(r.y0, page.height)};width:${pct(r.x1 - r.x0, page.width)};height:${pct(r.y1 - r.y0, page.height)}"><b>${id}</b></span>`;
					})
					.join('');
			}
		}
		L.item.classList.add('is-live-drawn');
		L.item.dispatchEvent(new Event('ex:boxes'));
		const ms = Math.round(performance.now() - t0);
		const pages = `${opened.pages} ${opened.pages === 1 ? 'page' : 'pages'}`;
		if (!L.checked && L.edit.value === L.original) {
			// Unchanged: the same pixels as the command line's?
			L.checked = true;
			const want = (L.item.dataset.fp || '').split(',').filter(Boolean);
			const got = await e.call<string[]>('fingerprint');
			const same = want.length > 0 && want.every((f, i) => got[i] === f);
			status(L, `${pages} · set here in ${ms} ms${same ? ' · same fingerprint as the CLI' : ''}`);
		} else status(L, `${pages} · set here in ${ms} ms`);
	} catch (err) {
		status(L, (err as Error).message.split('\n')[0].slice(0, 140), 'error');
	} finally {
		L.busy = false;
		if (L.again) {
			L.again = false;
			void set(L);
		}
	}
}

/** The line of the editor under a point, or at the caret: its element's id. */
function lineAt(L: Live, index: number) {
	return (L.code.children[index] as HTMLElement | undefined)?.dataset.id ?? '';
}

function start(item: HTMLElement): Live | null {
	const button = item.querySelector<HTMLButtonElement>('[data-live]');
	const body = item.querySelector<HTMLElement>('[data-code-body]');
	const pre = item.querySelector<HTMLElement>('.code__pre');
	const code = pre?.querySelector<HTMLElement>('code');
	if (!button || !body || !pre || !code) return null;
	const original = code.textContent || '';
	const edit = document.createElement('textarea');
	edit.className = 'code__edit';
	edit.spellcheck = false;
	edit.autocapitalize = 'off';
	edit.setAttribute('autocomplete', 'off');
	edit.setAttribute('autocorrect', 'off');
	edit.wrap = 'off';
	edit.value = original;
	edit.setAttribute('aria-label', `${item.querySelector('.code__file')?.textContent ?? 'The document'}, editable`);
	const reset = document.createElement('button');
	reset.type = 'button';
	reset.className = 'code__reset';
	reset.textContent = 'Reset';
	reset.hidden = true;
	button.before(reset);
	const out = item.querySelector<HTMLElement>('[data-run-out]');
	const L: Live = {
		item,
		original,
		edit,
		code,
		pre,
		out,
		outText: out?.textContent ?? '',
		label: button.querySelector('[data-live-label]'),
		button,
		reset,
		timer: 0,
		busy: false,
		again: false,
		checked: false,
		ids: new Set(),
	};
	try {
		L.ids = elementIds(JSON.parse(original));
	} catch {}
	edit.addEventListener('input', () => {
		paint(L);
		reset.hidden = edit.value === original;
		clearTimeout(L.timer);
		L.timer = window.setTimeout(() => void set(L), 140);
	});
	edit.addEventListener('scroll', () => {
		pre.scrollTop = edit.scrollTop;
		pre.scrollLeft = edit.scrollLeft;
	});
	// Pointing from the editor: the line under the pointer, or the caret's.
	const lh = () => parseFloat(getComputedStyle(code.children[0] ?? code).lineHeight) || 19.8;
	edit.addEventListener('pointermove', (e) => {
		const r = edit.getBoundingClientRect();
		const top = parseFloat(getComputedStyle(edit).paddingTop);
		const i = Math.floor((e.clientY - r.top + edit.scrollTop - top) / lh());
		item.dispatchEvent(new CustomEvent('ex:point', { detail: { id: lineAt(L, i) } }));
	});
	edit.addEventListener('pointerleave', () => item.dispatchEvent(new CustomEvent('ex:point', { detail: { id: '' } })));
	// The caret picks the element it is in (examples.ts keeps the pick lit).
	const caret = () => {
		if (document.activeElement !== edit) return;
		const i = edit.value.slice(0, edit.selectionStart).split('\n').length - 1;
		item.dispatchEvent(new CustomEvent('ex:pick', { detail: { id: lineAt(L, i) } }));
	};
	edit.addEventListener('keyup', caret);
	edit.addEventListener('click', caret);
	// Picked on the page: the caret goes where an edit most likely starts, the
	// end of the element's first text; failing that, the end of its id line.
	item.addEventListener('ex:caret', (e) => {
		if (edit.hidden) return;
		const id = (e as CustomEvent<{ id: string }>).detail.id;
		const mine = ([...L.code.children] as HTMLElement[]).flatMap((l, k) => (l.dataset.id === id ? [k] : []));
		if (!mine.length) return;
		const rows = edit.value.split('\n');
		let row = mine[0];
		let col = rows[row].length - rows[row].trimStart().length;
		const text = mine.find((k) => /"text":\s*"/.test(rows[k]));
		const named = mine.find((k) => /"id":/.test(rows[k]));
		if (text != null) {
			const m = /"text":\s*"((?:[^"\\]|\\.)*)"/.exec(rows[text]);
			if (m) {
				row = text;
				col = m.index + m[0].length - 1;
			}
		} else if (named != null) {
			row = named;
			col = rows[named].length;
		}
		let at = col;
		for (let k = 0; k < row; k++) at += rows[k].length + 1;
		edit.focus({ preventScroll: true });
		edit.setSelectionRange(at, at);
	});
	reset.addEventListener('click', () => {
		edit.value = original;
		paint(L);
		reset.hidden = true;
		void set(L);
		edit.focus();
	});
	// The deck's other slides are drawn when they come up.
	item.addEventListener('ex:slide', () => L.item.classList.contains('is-live') && void set(L));
	body.append(edit);
	return L;
}

/** Turns live editing on for an example, loading the engine if it has to; or off again. */
export async function toggle(item: HTMLElement) {
	let L = lives.get(item);
	if (L && item.classList.contains('is-live')) {
		// Off: the engine's own render again, the file as it is.
		item.classList.remove('is-live', 'is-live-drawn');
		L.button.setAttribute('aria-pressed', 'false');
		if (L.label) L.label.textContent = 'Edit live';
		L.edit.hidden = true;
		L.reset.hidden = true;
		L.edit.value = L.original;
		paint(L);
		for (const c of item.querySelectorAll('.sheet__live')) c.remove();
		status(L, L.outText);
		delete L.out?.dataset.state;
		return;
	}
	if (!L) {
		L = start(item) ?? undefined;
		if (!L) return;
		lives.set(item, L);
	}
	const live = L;
	live.button.setAttribute('aria-pressed', 'true');
	live.button.disabled = true;
	item.classList.add('is-loading');
	const say = (f: number) => {
		if (live.label) live.label.textContent = f < 1 ? `Loading ${Math.round(f * 100)}%` : 'Live';
		item.style.setProperty('--load', String(f));
	};
	say(0);
	try {
		const e = await load(say);
		const base = `/examples/${item.dataset.ex}/`;
		for (const f of (item.dataset.fonts || '').split('|').filter(Boolean)) {
			if (fonts.has(f)) continue;
			// Served without brackets or commas in the name (astro.config.mjs).
			const b = await bytes(`/examples/fonts/${f.replace(/[[\],]/g, (c) => (c === ']' ? '' : '-'))}`);
			await e.call('addFont', [b], [b]);
			fonts.add(f);
		}
		for (const f of (item.dataset.files || '').split('|').filter(Boolean)) {
			const b = await bytes(base + f.split('/').map(encodeURIComponent).join('/'));
			await e.call('addFile', [f, b], [b]);
		}
		say(1);
		item.classList.add('is-live');
		live.edit.hidden = false;
		live.edit.scrollTop = live.pre.scrollTop;
		live.edit.focus({ preventScroll: true });
		await set(live);
	} catch (err) {
		live.button.setAttribute('aria-pressed', 'false');
		if (live.label) live.label.textContent = 'Edit live';
		status(live, `The engine could not start: ${(err as Error).message}`, 'error');
	} finally {
		live.button.disabled = false;
		item.classList.remove('is-loading');
	}
}
