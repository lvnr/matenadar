/**
 * The construction layer. Hairlines run through the whole page as they run
 * through a drawing before it is inked: two rails at the edges of the
 * sheet, the baselines and cap heights of the big headlines, the trims of
 * the example pages carried out to the rails with crop ticks and their
 * sizes, rings where something is centred. Each section draws its own in an
 * SVG behind its content, measured from the page as laid out, so the lines
 * scroll with it and meet the next section's.
 *
 * The light: near the pointer, one soft circle of the process inks (cyan,
 * cobalt, magenta, yellow) turning slowly, seen only through what the
 * construction draws: its lines and marks, the hero's screen of dots, the
 * outlines of the big words. It follows the pointer a beat late and goes
 * out a while after the pointer rests. Only a small canvas round it is
 * painted, in the sections it reaches, and nothing is drawn while it is
 * out. On a screen that shows more than paper white, its middle burns
 * brighter than white (light-hot.ts).
 */

import { Hot } from './light-hot';

const NS = 'http://www.w3.org/2000/svg';
type Pt = [number, number];
interface Box {
	x: number;
	y: number;
	w: number;
	h: number;
	x2: number;
	y2: number;
}

/** A big word's outline as the light finds it: its letters where they would be untranslated. */
interface Word {
	/** The element whose transform moves the word (a drift, a marquee). */
	carrier: HTMLElement;
	font: string;
	size: number;
	glyphs: { ch: string; x: number; y: number }[];
}

interface Label {
	text: string;
	x: number;
	y: number;
	align: CanvasTextAlign;
	rotate: number;
}

/** A word set in a screen of dots (the footer's name): its letters, and the screen's pitch, dot and origin. */
interface Screened extends Word {
	pitch: number;
	r: number;
	ox: number;
	oy: number;
}

/** A screen of dots (the hero's paper), and the fade its CSS mask gives it. */
interface Screen {
	x: number;
	y: number;
	w: number;
	h: number;
	pitch: number;
	r: number;
	alpha: number;
	/** Ellipse centre and radii as shares of the box, and the gradient's stops. */
	fade: [number, number, number, number, number, number] | null;
}

interface Light {
	canvas: HTMLCanvasElement;
	ctx: CanvasRenderingContext2D;
	hot: Hot | null;
	side: number;
	dpr: number;
	at: string;
	on: boolean;
	/** Screens' dot tiles, made for this canvas. */
	tiles: Map<string, CanvasPattern>;
	/** Where a screened word is cut out before it joins the ground. */
	scratch: HTMLCanvasElement | null;
}

interface Layer {
	el: HTMLElement;
	kind: string;
	svg: SVGSVGElement;
	base: SVGGElement;
	width: number;
	height: number;
	visible: boolean;
	drawn: boolean;
	/** When its lines began drawing in, and when they will all be drawn: the light waits for them. */
	drawnAt: number;
	readyAt: number;
	// What the light finds.
	strokes: Path2D;
	dashes: Path2D[];
	nodes: Path2D;
	labels: Label[];
	words: Word[];
	screened: Screened[];
	screens: Screen[];
	marks: number;
	keyed: Map<string, string[]>;
	light: Light | null;
}

// ------------------------------------------------------------------ geometry

const crisp = (v: number) => Math.round(v) + 0.5;

function box(x: number, y: number, w: number, h: number): Box {
	return { x, y, w, h, x2: x + w, y2: y + h };
}

/** An element's box in a layer's coordinates, ignoring transforms (the
 *  reveals and drifts move things; the construction stays where they rest). */
function offsetBox(el: HTMLElement, root: HTMLElement): Box {
	let x = 0;
	let y = 0;
	let n: HTMLElement | null = el;
	while (n && n !== root) {
		x += n.offsetLeft;
		y += n.offsetTop;
		const parent = n.offsetParent as HTMLElement | null;
		if (!parent) break;
		// A parent that is not the root but contains it: measure from the root instead.
		if (parent !== root && parent.contains(root)) {
			const r = root.getBoundingClientRect();
			const p = parent.getBoundingClientRect();
			x -= r.left - p.left;
			y -= r.top - p.top;
			break;
		}
		n = parent;
	}
	return box(x, y, el.offsetWidth, el.offsetHeight);
}

function union(boxes: Box[]): Box {
	const x = Math.min(...boxes.map((b) => b.x));
	const y = Math.min(...boxes.map((b) => b.y));
	const x2 = Math.max(...boxes.map((b) => b.x2));
	const y2 = Math.max(...boxes.map((b) => b.y2));
	return box(x, y, x2 - x, y2 - y);
}

/** An element's translation now, from its transform. */
function shift(el: HTMLElement): Pt {
	const t = getComputedStyle(el).transform;
	if (!t || t === 'none') return [0, 0];
	const m = new DOMMatrixReadOnly(t);
	return [m.m41, m.m42];
}

// ------------------------------------------------------------------ type metrics

const metricsCache = new Map<string, { asc: number; cap: number; xh: number; up: number }>();
const mctx = document.createElement('canvas').getContext('2d');

const fontOf = (cs: CSSStyleDeclaration) => `${cs.fontStyle} ${cs.fontWeight} ${cs.fontSize} ${cs.fontFamily}`;

function metrics(cs: CSSStyleDeclaration) {
	const font = fontOf(cs);
	let m = metricsCache.get(font);
	if (m || !mctx) return m ?? { asc: 0.9 * parseFloat(cs.fontSize), cap: 0.7 * parseFloat(cs.fontSize), xh: 0.5 * parseFloat(cs.fontSize), up: 0.75 * parseFloat(cs.fontSize) };
	mctx.font = font;
	const H = mctx.measureText('H');
	const x = mctx.measureText('x');
	const d = mctx.measureText('d');
	m = { asc: H.fontBoundingBoxAscent, cap: H.actualBoundingBoxAscent, xh: x.actualBoundingBoxAscent, up: d.actualBoundingBoxAscent };
	metricsCache.set(font, m);
	return m;
}

interface Line {
	y: number;
	x0: number;
	x1: number;
	cap: number;
	xh: number;
	up: number;
}

/** The baselines of an element's lines of text, in the layer's coordinates. */
function lines(el: HTMLElement, root: HTMLElement): Line[] {
	const origin = offsetBox(el, root);
	const er = el.getBoundingClientRect();
	const out: Line[] = [];
	const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
	for (let n = walker.nextNode(); n; n = walker.nextNode()) {
		if (!n.textContent?.trim() || !n.parentElement) continue;
		const m = metrics(getComputedStyle(n.parentElement));
		const range = document.createRange();
		range.selectNodeContents(n);
		for (const r of range.getClientRects()) {
			if (r.width < 2) continue;
			const y = origin.y + (r.top - er.top) + m.asc;
			const x0 = origin.x + (r.left - er.left);
			const x1 = x0 + r.width;
			const same = out.find((l) => Math.abs(l.y - y) < 6);
			if (same) {
				same.x0 = Math.min(same.x0, x0);
				same.x1 = Math.max(same.x1, x1);
				same.cap = Math.max(same.cap, m.cap);
				same.xh = Math.max(same.xh, m.xh);
				same.up = Math.max(same.up, m.up);
			} else out.push({ y, x0, x1, cap: m.cap, xh: m.xh, up: m.up });
		}
	}
	return out.sort((a, b) => a.y - b.y);
}

// ------------------------------------------------------------------ rails

/** The rails sit between the edge of the screen and the text column. */
function rails(): [number, number] | null {
	const vw = document.documentElement.clientWidth;
	if (vw < 720) return null;
	const pad = Math.min(56, Math.max(20, vw * 0.04));
	const left = Math.max(0, (vw - 1360) / 2) + pad;
	const r = Math.min(44, Math.max(12, left - 24));
	return [crisp(r), crisp(vw - r) - 1];
}

// ------------------------------------------------------------------ drawing

/**
 * `light: false` keeps a line out of the light; `draw: false` lights a line
 * something else draws; `key` names it for trace(); `seq` and `dur` time its
 * drawing in (ms), where a section draws its own in an order of its own.
 */
type Opts = { light?: boolean; key?: string; draw?: boolean; seq?: number; dur?: number };

function pen(L: Layer) {
	const mk = <K extends keyof SVGElementTagNameMap>(tag: K, attrs: Record<string, string | number>, o: Opts = {}) => {
		const e = document.createElementNS(NS, tag);
		for (const k in attrs) e.setAttribute(k, String(attrs[k]));
		if (o.seq != null) e.dataset.seq = String(o.seq);
		if (o.dur != null) e.dataset.dur = String(o.dur);
		L.base.append(e);
		return e;
	};
	const lit = (path: Path2D, dashed = false) => {
		if (dashed) L.dashes.push(path);
		else L.strokes.addPath(path);
		L.marks++;
	};
	const poly = (pts: Pt[], cls = 'g', o: Opts = {}) => {
		if (pts.length < 2) return;
		const d = 'M' + pts.map((p) => `${p[0].toFixed(1)} ${p[1].toFixed(1)}`).join('L');
		const dashed = cls.includes('dash');
		if (o.draw !== false) mk('path', dashed ? { d, class: cls } : { d, class: cls, pathLength: 1 }, o);
		if (o.key) L.keyed.set(o.key, [...(L.keyed.get(o.key) ?? []), d]);
		if (o.light !== false) lit(new Path2D(d), dashed);
	};
	const line = (x1: number, y1: number, x2: number, y2: number, cls = 'g', o: Opts = {}) => {
		if (Math.abs(x1 - x2) < 0.01) x1 = x2 = crisp(x1);
		if (Math.abs(y1 - y2) < 0.01) y1 = y2 = crisp(y1);
		if (Math.hypot(x2 - x1, y2 - y1) < 2) return;
		poly(
			[
				[x1, y1],
				[x2, y2],
			],
			cls,
			o,
		);
	};
	const path = (d: string, cls: string, o: Opts = {}) => {
		mk('path', { d, class: cls }, o);
		if (o.light !== false) lit(new Path2D(d));
	};
	/**
	 * A big word's letters, each where the page set it (so kerning and
	 * tracking come along), measured with its carrier's transform taken off.
	 * Letters inside an <i> (separators) are left out.
	 */
	const measure = (el: HTMLElement, carrier: HTMLElement): Word | null => {
		const cs = getComputedStyle(el);
		if (cs.display === 'none') return null;
		const m = metrics(cs);
		const lr = L.el.getBoundingClientRect();
		// The layer's coordinates start inside its border, as its SVG's do.
		const ox = lr.left + L.el.clientLeft;
		const oy = lr.top + L.el.clientTop;
		const rest = shift(carrier);
		const glyphs: Word['glyphs'] = [];
		const range = document.createRange();
		const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
		for (let n = walker.nextNode() as Text | null; n; n = walker.nextNode() as Text | null) {
			if (n.parentElement?.closest('i')) continue;
			const text = n.data;
			for (let i = 0; i < text.length; i++) {
				const ch = text[i];
				if (/\s/.test(ch)) continue;
				range.setStart(n, i);
				range.setEnd(n, i + 1);
				const r = range.getBoundingClientRect();
				if (!r.width) continue;
				glyphs.push({ ch, x: r.left - ox - rest[0], y: r.top - oy - rest[1] + m.asc });
			}
		}
		return glyphs.length ? { carrier, font: fontOf(cs), size: parseFloat(cs.fontSize), glyphs } : null;
	};
	return {
		poly,
		line,
		path,
		ghost: (pts: Pt[]) => poly(pts, '', { draw: false }),
		circle(cx: number, cy: number, r: number, cls = 'g', o: Opts = {}) {
			const dashed = cls.includes('dash');
			if (o.draw !== false) mk('circle', dashed ? { cx, cy, r, class: cls } : { cx, cy, r, class: cls, pathLength: 1 }, o);
			if (o.light !== false) {
				// From three o'clock and clockwise, as SVG draws a circle, so the dashes meet.
				const c = new Path2D();
				c.moveTo(cx + r, cy);
				c.arc(cx, cy, r, 0, Math.PI * 2);
				lit(c, dashed);
			}
		},
		node(x: number, y: number, s = 5, o: Opts = {}) {
			const x0 = crisp(x) - s / 2;
			const y0 = crisp(y) - s / 2;
			mk('rect', { x: x0, y: y0, width: s, height: s, class: 'g-node' }, o);
			L.nodes.rect(x0, y0, s, s);
			L.marks++;
		},
		reg(x: number, y: number, r = 7) {
			mk('circle', { cx: x, cy: y, r, class: 'g-reg' });
			const c = new Path2D();
			c.moveTo(x + r, y);
			c.arc(x, y, r, 0, Math.PI * 2);
			lit(c);
			path(`M${x - r - 4} ${crisp(y)}H${x + r + 4}M${crisp(x)} ${y - r - 4}V${y + r + 4}`, 'g-reg');
		},
		label(x: number, y: number, text: string, anchor: 'start' | 'middle' | 'end' = 'start', rotate = 0, o: Opts = {}) {
			const t = mk('text', { x, y, class: 'g-label', 'text-anchor': anchor, ...(rotate ? { transform: `rotate(${rotate} ${x} ${y})` } : {}) }, o);
			t.textContent = text;
			L.labels.push({ text, x, y, align: anchor === 'middle' ? 'center' : anchor === 'end' ? 'right' : 'left', rotate });
		},
		/** Crop ticks at a corner: dx, dy point away from the sheet. */
		ticks(x: number, y: number, dx: number, dy: number, gap = 7, len = 15) {
			path(`M${x + dx * gap} ${crisp(y)}H${x + dx * (gap + len)}M${crisp(x)} ${y + dy * gap}V${y + dy * (gap + len)}`, 'g-tick');
		},
		/** A dimension along x, with end ticks and the measure in the middle. */
		dim(x1: number, x2: number, y: number, text: string) {
			const mid = (x1 + x2) / 2;
			const half = text.length * 3.1 + 8;
			line(x1, y, mid - half, y, 'g g-dim');
			line(mid + half, y, x2, y, 'g g-dim');
			path(`M${crisp(x1)} ${y - 4}V${y + 4}M${crisp(x2)} ${y - 4}V${y + 4}`, 'g-tick');
			this.label(mid, y + 3.5, text, 'middle');
		},
		/** A dimension along y. */
		vdim(x: number, y1: number, y2: number, text: string) {
			const mid = (y1 + y2) / 2;
			const half = text.length * 3.1 + 8;
			line(x, y1, x, mid - half, 'g g-dim');
			line(x, mid + half, x, y2, 'g g-dim');
			path(`M${x - 4} ${crisp(y1)}H${x + 4}M${x - 4} ${crisp(y2)}H${x + 4}`, 'g-tick');
			this.label(x + 3.5, mid, text, 'middle', -90);
		},
		/** A big word's outline, for the light. */
		word(el: HTMLElement, carrier: HTMLElement) {
			const w = measure(el, carrier);
			if (!w) return;
			L.words.push(w);
			L.marks++;
		},
		/**
		 * A word printed as a screen of dots (its CSS background, clipped to the
		 * text), for the light: its letters filled with the same dots, so the
		 * light finds the dots the page shows.
		 */
		screened(el: HTMLElement) {
			const w = measure(el, el);
			if (!w) return;
			const cs = getComputedStyle(el);
			const pitch = parseFloat(cs.backgroundSize) || 6;
			const b = offsetBox(el, L.el);
			L.screened.push({ ...w, pitch, r: pitch * 0.36, ox: b.x, oy: b.y });
			L.marks++;
		},
		screen(s: Screen) {
			L.screens.push(s);
			L.marks++;
		},
	};
}
type Pen = ReturnType<typeof pen>;

// ------------------------------------------------------------------ what each section draws

function railsOf(L: Layer, p: Pen, from = 0) {
	const r = rails();
	if (!r) return null;
	p.line(r[0], from, r[0], L.height, 'g g-rail', { key: 'rail-l' });
	p.line(r[1], from, r[1], L.height, 'g g-rail', { key: 'rail-r' });
	return r;
}

/** The section's top rule (the CSS border is hidden once this draws it). */
function edge(L: Layer, p: Pen, r: [number, number] | null) {
	const cs = getComputedStyle(L.el);
	if (parseFloat(cs.borderTopWidth) > 0) {
		p.line(0, 0, L.width, 0, 'g g-edge');
		if (r) {
			p.node(r[0], 0.5);
			p.node(r[1], 0.5);
		}
	}
	if (parseFloat(cs.borderBottomWidth) > 0) {
		p.line(0, L.height - 1, L.width, L.height - 1, 'g g-edge');
		if (r) {
			p.node(r[0], L.height - 0.5);
			p.node(r[1], L.height - 0.5);
		}
	}
}

/** Baseline and cap height of a headline, out to the rails. */
function headline(L: Layer, p: Pen, h: HTMLElement, r: [number, number] | null) {
	const ls = lines(h, L.el);
	if (!ls.length) return;
	const x0 = r ? r[0] : 0;
	const x1 = r ? r[1] : L.width;
	const first = ls[0];
	const last = ls[ls.length - 1];
	p.line(x0, first.y - first.cap, x1, first.y - first.cap, 'g g-dash');
	p.line(x0, first.y, x1, first.y, 'g g-base');
	// The labels sit just past the words, as annotations of them; at the rail
	// when the line runs all the way across.
	const after = first.x1 + 22 < x1 - 80;
	const lx = after ? first.x1 + 22 : x1 - 8;
	const anchor = after ? 'start' : 'end';
	p.label(lx, first.y - first.cap - 6, 'cap height', anchor);
	p.label(lx, first.y - 6, 'baseline', anchor);
	p.node(first.x0, first.y);
	if (last !== first) {
		p.line(x0, last.y, x1, last.y, 'g g-base');
		p.node(last.x0, last.y);
	}
}

interface SheetOpts {
	head?: Element | null;
	caption?: Element | null;
	dims?: string;
	flip?: boolean;
	dimAbove?: number;
	from?: number;
	to?: number;
	nodes?: boolean;
}

/** A page's trim carried out to the rails, crop ticks at its corners, its size. */
function sheet(L: Layer, p: Pen, trim: Box, outer: Box, r: [number, number] | null, o: SheetOpts) {
	const from = o.from ?? (r ? r[0] : 0);
	const to = o.to ?? (r ? r[1] : L.width);
	p.line(from, trim.y, to, trim.y);
	p.line(from, trim.y2, to, trim.y2);
	const top = o.head ? offsetBox(o.head as HTMLElement, L.el).y2 + 22 : outer.y - 64;
	const bottom = o.caption ? offsetBox(o.caption as HTMLElement, L.el).y - 12 : outer.y2 + 64;
	p.line(trim.x, top, trim.x, bottom);
	p.line(trim.x2, top, trim.x2, bottom);
	// Ticks just outside the paper, on the trim lines.
	const gx = trim.x - outer.x + 7;
	const gy = trim.y - outer.y + 7;
	p.ticks(trim.x, trim.y, -1, -1, Math.max(7, gx), 14);
	p.ticks(trim.x2, trim.y, 1, -1, Math.max(7, outer.x2 - trim.x2 + 7), 14);
	p.ticks(trim.x, trim.y2, -1, 1, Math.max(7, gy), 14);
	p.ticks(trim.x2, trim.y2, 1, 1, Math.max(7, outer.y2 - trim.y2 + 7), 14);
	if (r && o.nodes !== false) {
		for (const y of [trim.y, trim.y2]) {
			if (from <= r[0] + 1) p.node(r[0], y);
			if (to >= r[1] - 1) p.node(r[1], y);
		}
	}
	const [dw, dh] = (o.dims || '').split('|');
	if (dw) p.dim(trim.x, trim.x2, outer.y - (o.dimAbove ?? 20), dw);
	if (dh) {
		const room = o.flip ? outer.x - (r ? r[0] : 0) : (r ? r[1] : L.width) - outer.x2;
		if (room > 34) p.vdim(o.flip ? outer.x - 18 : outer.x2 + 18, trim.y, trim.y2, dh);
	}
}

/** The sheets of an example as shown: their trim, their size, a spread's fold. */
function sheetsOf(L: Layer, p: Pen, root: HTMLElement, r: [number, number] | null, extra: Partial<SheetOpts> = {}) {
	const sheets = [...root.querySelectorAll<HTMLElement>('.sheet')].filter((s) => s.offsetParent !== null);
	if (!sheets.length) return;
	const outer = union(sheets.map((s) => offsetBox(s, L.el)));
	const t = sheets.length === 1 ? sheets[0].querySelector<HTMLElement>('[data-trim]') : null;
	const trim = t ? offsetBox(t, L.el) : outer;
	const stage = root.querySelector<HTMLElement>('[data-stage]');
	sheet(L, p, trim, outer, r, { dims: stage?.dataset.dims, dimAbove: root.dataset.kind === 'cover' ? 54 : 20, ...extra });
	// The fold of a spread, marked above and below.
	if (sheets.length === 2) {
		const g = offsetBox(sheets[1], L.el).x;
		p.line(g, outer.y - 26, g, outer.y - 8, 'g g-dash');
		p.line(g, outer.y2 + 8, g, outer.y2 + 26, 'g g-dash');
	}
}

const builders: Record<string, (L: Layer, p: Pen) => void> = {
	/**
	 * The glyph's construction, run out to the edges of the sheet and drawn
	 * in order as the page arrives: across at its cap height and the foot of
	 * its bowl, down its stems, then the bowl's centre lines, its rings, the
	 * handle's axis and the points they pin.
	 */
	hero(L, p) {
		const r = rails();
		if (r) {
			// The rails start at the bottom crop marks and run down the page.
			p.line(r[0], L.height - 18, r[0], L.height, 'g g-rail', { key: 'rail-l' });
			p.line(r[1], L.height - 18, r[1], L.height, 'g g-rail', { key: 'rail-r' });
		}
		const screen = L.el.querySelector<HTMLElement>('.hero__screen');
		if (screen) {
			const b = offsetBox(screen, L.el);
			p.screen({ x: b.x, y: b.y, w: b.w, h: b.h, pitch: 13, r: 1, alpha: 0.85, fade: [0.72, 0.44, 0.7, 0.7, 0.1, 0.72] });
		}
		const glyph = L.el.querySelector<HTMLElement>('[data-glyph]');
		if (!glyph) return;
		const b = offsetBox(glyph, L.el);
		const k = b.w / 100;
		const X = (u: number) => b.x + u * k;
		const Y = (v: number) => b.y + v * k;
		const W = L.width;
		const H = L.height;
		// Down from the top crop marks (the header sits above them).
		const T = 84;
		const c = 'g g-hero';
		p.line(0, Y(14), W, Y(14), c, { seq: 80, dur: 1300 });
		p.line(W, Y(86), 0, Y(86), c, { seq: 260, dur: 1300 });
		p.line(X(22.5), T, X(22.5), H, c, { seq: 440, dur: 1100 });
		p.line(X(64.5), T, X(64.5), H, c, { seq: 580, dur: 1100 });
		p.line(0, Y(58), W, Y(58), `${c} g-dash`, { seq: 760, dur: 900 });
		p.line(X(43.5), T, X(43.5), H, `${c} g-dash`, { seq: 860, dur: 900 });
		p.circle(X(43.5), Y(58), 28 * k, `${c} g-ring`, { seq: 980, dur: 1200 });
		p.circle(X(43.5), Y(58), 14 * k, `${c} g-ring`, { seq: 1100, dur: 1100 });
		p.circle(X(43.5), Y(58), 21 * k, `${c} g-ring g-dash`, { seq: 1220, dur: 900 });
		p.line(X(43.5), Y(58), X(43.5 + 21 * Math.SQRT1_2), Y(58 + 21 * Math.SQRT1_2), c, { seq: 1300, dur: 600 });
		// The handle's axis, a beat after the rest (the handle itself is the glyph's to draw).
		p.line(X(94), Y(2), X(94), Y(40), `${c} g-dash`, { seq: 1400, dur: 700 });
		const pins: Pt[] = [
			[22.5, 14],
			[22.5, 58],
			[64.5, 58],
			[64.5, 21],
			[43.5, 86],
		];
		pins.forEach(([u, v], i) => p.node(X(u), Y(v), 5, { seq: 1500 + i * 70, dur: 400 }));
		p.path(`M${X(43.5) - 6} ${crisp(Y(58))}H${X(43.5) + 6}M${crisp(X(43.5))} ${Y(58) - 6}V${Y(58) + 6}`, 'g g-hero', { seq: 1560, dur: 400 });
	},
	marquee(L, p) {
		const r = railsOf(L, p);
		edge(L, p, r);
		const track = L.el.querySelector<HTMLElement>('.marquee__row--a .marquee__track');
		if (track) for (const s of track.querySelectorAll<HTMLElement>('span')) p.word(s, track);
	},
	examples(L, p) {
		const r = railsOf(L, p);
		for (const h of L.el.querySelectorAll<HTMLElement>('[data-baselines]')) headline(L, p, h, r);
		// The shelf the thumbnails stand on, the chosen one pinned.
		const picks = [...L.el.querySelectorAll<HTMLElement>('.ex__pick')];
		const thumbs = picks.map((pk) => pk.querySelector<HTMLElement>('.ex__thumb')).filter((t): t is HTMLElement => !!t && t.offsetParent !== null);
		if (thumbs.length) {
			const bs = thumbs.map((t) => offsetBox(t, L.el));
			const y = Math.max(...bs.map((b) => b.y2));
			p.line(r ? r[0] : 0, y, r ? r[1] : L.width, y, 'g g-base');
			const on = picks.findIndex((pk) => pk.getAttribute('aria-selected') === 'true');
			if (on >= 0 && bs[on]) {
				p.node(bs[on].x, y);
				p.node(bs[on].x2, y);
			}
		}
		const item = L.el.querySelector<HTMLElement>('.ex__item:not([hidden])');
		if (item) sheetsOf(L, p, item, r, { head: item.querySelector('.ex__head'), caption: item.querySelector('.ex__caption') });
		const word = L.el.querySelector<HTMLElement>('[data-giant]');
		if (word) p.word(word, word);
	},
	build(L, p) {
		const r = railsOf(L, p);
		edge(L, p, r);
		for (const h of L.el.querySelectorAll<HTMLElement>('[data-baselines]')) headline(L, p, h, r);
		const stage = L.el.querySelector<HTMLElement>('[data-build-stage]');
		if (stage) sheetsOf(L, p, stage, r, { head: L.el.querySelector('.build__head'), caption: L.el.querySelector('.build__steps') });
		const word = L.el.querySelector<HTMLElement>('[data-giant]');
		if (word) p.word(word, word);
	},
	aldus(L, p) {
		const r = railsOf(L, p);
		edge(L, p, r);
		for (const h of L.el.querySelectorAll<HTMLElement>('[data-baselines]')) headline(L, p, h, r);
		// The bookplate: a double rule, its corners pinned, carried out to the rail.
		const bp = L.el.querySelector<HTMLElement>('[data-bookplate]');
		if (bp) {
			const b = offsetBox(bp, L.el);
			const rect = (q: Box, cls: string) =>
				p.poly(
					[
						[crisp(q.x), crisp(q.y)],
						[crisp(q.x2), crisp(q.y)],
						[crisp(q.x2), crisp(q.y2)],
						[crisp(q.x), crisp(q.y2)],
						[crisp(q.x), crisp(q.y)],
					],
					cls,
				);
			rect(b, 'g g-strong');
			rect(box(b.x + 7, b.y + 7, b.w - 14, b.h - 14), 'g g-dash');
			for (const [x, y] of [
				[b.x, b.y],
				[b.x2, b.y],
				[b.x, b.y2],
				[b.x2, b.y2],
			])
				p.node(x, y, 7);
			if (r) {
				p.line(b.x2, b.y, r[1], b.y);
				p.line(b.x2, b.y2, r[1], b.y2);
				p.node(r[1], b.y);
				p.node(r[1], b.y2);
			}
		}
		// The wall's rows sit between two rules.
		for (const row of L.el.querySelectorAll<HTMLElement>('.wall__row')) {
			const img = row.querySelector<HTMLElement>('img');
			if (!img) continue;
			const b = offsetBox(img, L.el);
			p.line(0, b.y - 14, L.width, b.y - 14);
			p.line(0, b.y2 + 14, L.width, b.y2 + 14, 'g g-dash');
		}
	},
	talks(L, p) {
		const r = railsOf(L, p);
		edge(L, p, r);
		for (const h of L.el.querySelectorAll<HTMLElement>('[data-baselines]')) headline(L, p, h, r);
		const page = L.el.querySelector<HTMLElement>('[data-proof-page]');
		if (page) {
			const b = offsetBox(page, L.el);
			sheet(L, p, b, b, r, { head: L.el.querySelector('.talks__head'), caption: L.el.querySelector('.proof__caption'), dims: '6 in|9 in', flip: true });
		}
		const caps = L.el.querySelector<HTMLElement>('[data-caps]');
		if (caps) {
			const c = offsetBox(caps, L.el);
			const cs = getComputedStyle(caps);
			const x0 = c.x + parseFloat(cs.paddingLeft);
			p.ghost([
				[x0, c.y + 0.5],
				[c.x2 - parseFloat(cs.paddingRight), c.y + 0.5],
			]);
			if (r) p.line(r[0], c.y, x0, c.y, 'g g-dash');
		}
	},
	anywhere(L, p) {
		const r = railsOf(L, p);
		edge(L, p, r);
		for (const h of L.el.querySelectorAll<HTMLElement>('[data-baselines]')) headline(L, p, h, r);
		const tabs = [...L.el.querySelectorAll<HTMLElement>('.rt__tab')];
		tabs.forEach((t, i) => {
			const b = offsetBox(t, L.el);
			if (i === 0) p.line(r ? r[0] : 0, b.y, b.x2, b.y);
			p.line(r ? r[0] : 0, b.y2, b.x2, b.y2);
			if (r) {
				if (i === 0) p.node(r[0], b.y);
				p.node(r[0], b.y2);
			}
		});
		const s = L.el.querySelector<HTMLElement>('[data-press-sheet]');
		if (s) {
			const b = offsetBox(s, L.el);
			sheet(L, p, b, b, r, { head: L.el.querySelector('.anywhere__head'), caption: L.el.querySelector('[data-press-fp]'), dims: '210 mm|297 mm' });
			// From the hash the code returns to the one under the page.
			const out = L.el.querySelector<HTMLElement>('.rt__panel:not([hidden]) .rt__hash');
			const fp = L.el.querySelector<HTMLElement>('.press__hash');
			if (out && fp) {
				const o = offsetBox(out, L.el);
				const f = offsetBox(fp, L.el);
				const y0 = crisp(o.y + o.h / 2);
				const y1 = crisp(f.y + f.h / 2);
				const gx = crisp(Math.max(o.x2 + 24, b.x - 28));
				const pts: Pt[] = [
					[o.x2 + 12, y0],
					[gx, y0],
					[gx, y1],
					[f.x - 12, y1],
				];
				p.poly(pts, 'g g-accent g-dash', { key: 'connector' });
				p.node(o.x2 + 12, y0, 5);
				p.node(f.x - 12, y1, 5);
			}
		}
	},
	closing(L, p) {
		const r = railsOf(L, p);
		edge(L, p, r);
		for (const h of L.el.querySelectorAll<HTMLElement>('[data-baselines]')) headline(L, p, h, r);
		// A registration target behind the command: rings, an axis, a cross.
		const cmd = L.el.querySelector<HTMLElement>('[data-closing-cmd]');
		if (cmd) {
			const c = offsetBox(cmd, L.el);
			const cx = c.x + c.w / 2;
			const cy = c.y + c.h / 2;
			const k = Math.min(1, L.width / 1440);
			p.circle(cx, cy, 118 * k);
			p.circle(cx, cy, 176 * k, 'g g-dash');
			p.circle(cx, cy, 252 * k, 'g g-accent');
			p.line(r ? r[0] : 0, cy, r ? r[1] : L.width, cy, 'g g-dash');
			p.line(cx, cy - 290 * k, cx, cy + 290 * k);
			p.reg(cx, cy - 252 * k, 6);
			p.reg(cx, cy + 252 * k, 6);
			if (r) {
				p.node(r[0], cy);
				p.node(r[1], cy);
			}
		}
	},
	footer(L, p) {
		const r = railsOf(L, p);
		edge(L, p, r);
		const slug = L.el.querySelector<HTMLElement>('.footer__slug');
		if (slug) {
			const s = offsetBox(slug, L.el);
			p.line(r ? r[0] : 0, s.y, r ? r[1] : L.width, s.y);
		}
		// The wordmark set on its lines, as a specimen sheet would show it; the light finds its dots.
		const word = L.el.querySelector<HTMLElement>('.footword__screen');
		if (word) {
			p.screened(word);
			const ls = lines(word, L.el);
			const l = ls[0];
			if (l) {
				const lab = r ? r[1] - 8 : L.width - 12;
				p.line(0, l.y - l.up, L.width, l.y - l.up, 'g g-dash');
				p.line(0, l.y - l.xh, L.width, l.y - l.xh, 'g g-accent');
				p.line(0, l.y, L.width, l.y, 'g g-base');
				p.label(lab, l.y - l.up - 6, 'ascender', 'end');
				p.label(lab, l.y - l.xh - 6, `x-height ${(l.xh / parseFloat(getComputedStyle(word).fontSize)).toFixed(2)} em`, 'end');
			}
		}
	},
};

// ------------------------------------------------------------------ the light

/** The light's radius, CSS px, and no more than this share of the screen's width. */
const RADIUS = 280;
const RADIUS_OF_WIDTH = 0.3;
/** Where the light has wholly fallen off, as a share of its radius. */
const REACH = 0.84;
/** The core's radius, as a share of the light's. */
const CORE = 180 / 330;
/** One turn of the light's colours, seconds. */
const TURN_S = 7.5;
/** How long after the pointer last moved the light goes out. */
const REST_MS = 5000;
/** The inks round the light: cyan, cobalt, magenta, yellow; deeper on paper so hairlines show them. */
const INKS = {
	light: ['#0099d6', '#2f45ff', '#e0007a', '#e8a900'],
	dark: ['#45dcff', '#8e9bff', '#ff5cbc', '#ffe04a'],
};

const TAU = Math.PI * 2;
const damp = (cur: number, to: number, rate: number, dt: number) => cur + (to - cur) * (1 - Math.exp(-rate * dt));

// ------------------------------------------------------------------ the layer

export interface Guides {
	refresh(el?: Element | null): void;
	/** Draws a named line again, once: a connection being made. */
	trace(el: Element | null, key: string): void;
}

export function mountGuides({ reduced }: { reduced: boolean }): Guides {
	const layers: Layer[] = [];
	const fine = matchMedia('(hover: hover) and (pointer: fine)').matches;
	const lit = fine && !reduced && !matchMedia('(forced-colors: active)').matches;
	const hdr = matchMedia('(dynamic-range: high)');
	const asked = new URLSearchParams(location.search).has('hdr');

	for (const el of document.querySelectorAll<HTMLElement>('[data-guides]')) {
		const svg = document.createElementNS(NS, 'svg');
		svg.setAttribute('class', 'guides');
		svg.setAttribute('aria-hidden', 'true');
		const base = document.createElementNS(NS, 'g');
		svg.append(base);
		// Behind everything the section holds, above its own background.
		el.prepend(svg);
		el.classList.add('has-guides');
		layers.push({
			el,
			kind: el.dataset.guides || '',
			svg,
			base,
			width: 0,
			height: 0,
			visible: false,
			drawn: reduced,
			drawnAt: 0,
			readyAt: 0,
			strokes: new Path2D(),
			dashes: [],
			nodes: new Path2D(),
			labels: [],
			words: [],
			screened: [],
			screens: [],
			marks: 0,
			keyed: new Map(),
			light: null,
		});
	}

	function build(L: Layer, fade = false) {
		L.base.replaceChildren();
		L.strokes = new Path2D();
		L.dashes = [];
		L.nodes = new Path2D();
		L.labels = [];
		L.words = [];
		L.screened = [];
		L.screens = [];
		L.marks = 0;
		L.keyed = new Map();
		L.width = L.el.clientWidth;
		L.height = L.el.clientHeight;
		const p = pen(L);
		try {
			builders[L.kind]?.(L, p);
		} catch (err) {
			console.warn('guides:', L.kind, err);
		}
		const now = performance.now();
		if (!L.drawn) L.base.classList.add('is-pending');
		if (L.visible && !L.drawn) drawIn(L);
		// Drawn again while still drawing in (the page settling as it loads): carry on from where it was.
		else if (L.drawn && !reduced && now < L.readyAt + 400) drawIn(L, now - L.drawnAt);
		else if (fade && !reduced) L.base.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 420, easing: 'ease-out' });
		kick();
	}

	/** Draws a layer's lines in, in their order; `elapsed` ms into it when it was already under way. */
	function drawIn(L: Layer, elapsed = 0) {
		L.drawn = true;
		L.drawnAt = performance.now() - elapsed;
		let i = 0;
		let j = 0;
		let end = 0;
		for (const e of L.base.children as HTMLCollectionOf<SVGElement>) {
			const draws = e.hasAttribute('pathLength');
			const seq = e.dataset.seq;
			const delay = seq != null ? +seq : draws ? Math.min(i++ * 40, 700) : 300 + Math.min(j++ * 25, 600);
			const duration = e.dataset.dur ? +e.dataset.dur : draws ? 1400 : 700;
			end = Math.max(end, delay + duration);
			if (delay + duration <= elapsed) continue;
			if (draws) e.animate([{ strokeDashoffset: 1 }, { strokeDashoffset: 0 }], { duration, delay: delay - elapsed, easing: 'cubic-bezier(0.22, 1, 0.36, 1)', fill: 'backwards' });
			else e.animate([{ opacity: 0 }, { opacity: 1 }], { duration, delay: delay - elapsed, fill: 'backwards' });
		}
		L.readyAt = L.drawnAt + end * 0.85;
		L.base.classList.remove('is-pending');
	}

	function buildAll() {
		for (const L of layers) build(L);
	}

	// ---------------------------------------------------------------- the light

	let raf = 0;
	let last = 0;
	let turn = 0;
	let lx = 0;
	let ly = 0;
	let la = 0;
	let px = -1e5;
	let py = -1e5;
	let movedAt = -1e9;
	let dpr = Math.min(2, window.devicePixelRatio || 1);
	let labelFont = '';

	function kick() {
		if (lit && !raf) raf = requestAnimationFrame(step);
	}

	function step(now: number) {
		raf = 0;
		const dt = last ? Math.min(0.05, (now - last) / 1000) : 1 / 60;
		last = now;
		// In the screen's coordinates: the light stays with the pointer while the page scrolls under it.
		const tx = px;
		const ty = py;
		const ta = px > -1e4 && now - movedAt < REST_MS && !document.hidden ? 1 : 0;
		// A light that was out comes up where it is wanted, rather than sliding in from where it last was.
		if (la < 0.01 && ta) {
			lx = tx;
			ly = ty;
		}
		lx = damp(lx, tx, 3.2, dt);
		ly = damp(ly, ty, 3.2, dt);
		la = Math.abs(la - ta) < 0.004 ? ta : damp(la, ta, ta > la ? 2.6 : px > -1e4 ? 1.4 : 5, dt);
		if (la > 0.003) turn = (turn + (TAU / TURN_S) * dt) % TAU;
		const dark = document.documentElement.dataset.theme === 'dark';
		const r = Math.min(RADIUS, document.documentElement.clientWidth * RADIUS_OF_WIDTH);
		// Everything read from the page is read first, before this frame writes to it.
		const boxes = la > 0.003 || layers.some((L) => L.light?.on) ? layers.map((L) => L.el.getBoundingClientRect()) : null;
		if (boxes) layers.forEach((L, i) => paint(L, boxes[i], r, dark, now));
		// On while the light is up (its colours turn) or on its way up or out; then nothing.
		if (ta > 0 || la !== ta) raf = requestAnimationFrame(step);
		else last = 0;
	}

	function makeLight(L: Layer): Light {
		const canvas = document.createElement('canvas');
		canvas.className = 'guides__light';
		canvas.setAttribute('aria-hidden', 'true');
		L.el.append(canvas);
		const ctx = canvas.getContext('2d')!;
		const lt: Light = { canvas, ctx, hot: null, side: 0, dpr: 0, at: '', on: true, tiles: new Map(), scratch: null };
		if (hdr.matches || asked) {
			lt.hot = new Hot(L.el, kick);
		}
		return lt;
	}

	function off(lt: Light) {
		lt.on = false;
		lt.canvas.hidden = true;
		lt.hot?.draw(null);
		lt.hot?.hide();
	}

	/** The dots of a screen, one tile at device resolution, for a context (the light's own, or its scratch). */
	function tile(lt: Light, pitch: number, r: number, on: CanvasRenderingContext2D = lt.ctx) {
		const key = `${pitch}/${r}/${dpr}/${on === lt.ctx ? 'l' : 's'}`;
		let pat = lt.tiles.get(key);
		if (!pat) {
			const n = Math.max(4, Math.round(pitch * dpr));
			const t = document.createElement('canvas');
			t.width = t.height = n;
			const tc = t.getContext('2d')!;
			tc.fillStyle = '#fff';
			tc.beginPath();
			tc.arc(n / 2, n / 2, (r * n) / pitch, 0, TAU);
			tc.fill();
			pat = on.createPattern(t, 'repeat')!;
			lt.tiles.set(key, pat);
		}
		return pat;
	}

	function paint(L: Layer, rect: DOMRect, r: number, dark: boolean, now: number) {
		const reach = r * REACH;
		// The light in the layer's coordinates, which start inside its border.
		const x = lx - rect.left - L.el.clientLeft;
		const y = ly - rect.top - L.el.clientTop;
		const ready = Math.min(1, Math.max(0, (now - L.readyAt) / 500));
		const a = la * ready;
		const on = a > 0.003 && L.marks > 0 && rect.bottom > 0 && rect.top < window.innerHeight && y > -reach && y < L.height + reach;
		if (!on) {
			if (L.light?.on) off(L.light);
			return;
		}
		const lt = (L.light ??= makeLight(L));
		const side = Math.ceil(2 * reach + 4);
		if (lt.side !== side || lt.dpr !== dpr) {
			lt.side = side;
			lt.dpr = dpr;
			const n = Math.ceil(side * dpr);
			lt.canvas.width = lt.canvas.height = n;
			lt.canvas.style.width = lt.canvas.style.height = `${side}px`;
			lt.hot?.resize(n, side);
			lt.tiles.clear();
			lt.at = '';
		}
		// Whole device pixels, so the lines it draws lie on the page's own.
		const bx = Math.round((x - side / 2) * dpr) / dpr;
		const by = Math.round((y - side / 2) * dpr) / dpr;
		const at = `${bx}px, ${by}px`;
		if (at !== lt.at) {
			lt.at = at;
			lt.canvas.style.transform = `translate(${at})`;
			lt.hot?.place(at);
		}
		if (!lt.on) {
			lt.on = true;
			lt.canvas.hidden = false;
		}
		const c = lt.ctx;
		c.setTransform(1, 0, 0, 1, 0, 0);
		c.globalCompositeOperation = 'source-over';
		c.globalAlpha = 1;
		c.clearRect(0, 0, lt.canvas.width, lt.canvas.height);
		c.setTransform(dpr, 0, 0, dpr, -bx * dpr, -by * dpr);
		const x0 = bx;
		const y0 = by;
		const x1 = bx + side;
		const y1 = by + side;

		// The ground, in white. First the screens, faded as their CSS fades them
		// (the fade takes everything drawn so far, so they come first).
		for (const s of L.screens) {
			if (s.x > x1 || s.x + s.w < x0 || s.y > y1 || s.y + s.h < y0) continue;
			const pat = tile(lt, s.pitch, s.r);
			const n = Math.max(4, Math.round(s.pitch * dpr));
			pat.setTransform(new DOMMatrix().translate(s.x, s.y).scale(s.pitch / n));
			c.globalAlpha = s.alpha;
			c.fillStyle = pat;
			c.fillRect(Math.max(x0, s.x), Math.max(y0, s.y), Math.min(x1, s.x + s.w) - Math.max(x0, s.x), Math.min(y1, s.y + s.h) - Math.max(y0, s.y));
			c.globalAlpha = 1;
			if (s.fade) {
				const [fx, fy, rx, ry, from, to] = s.fade;
				c.save();
				c.globalCompositeOperation = 'destination-in';
				c.translate(s.x + fx * s.w, s.y + fy * s.h);
				c.scale(rx * s.w, ry * s.h);
				const g = c.createRadialGradient(0, 0, 0, 0, 0, 1);
				g.addColorStop(from, '#000');
				g.addColorStop(to, 'rgba(0,0,0,0)');
				c.fillStyle = g;
				c.fillRect(-4, -4, 8, 8);
				c.restore();
			}
		}
		// The lines, a little heavier than the page's so their colour reads.
		c.strokeStyle = '#fff';
		c.fillStyle = '#fff';
		c.lineWidth = 1.25;
		c.stroke(L.strokes);
		if (L.dashes.length) {
			c.setLineDash([3, 5]);
			for (const d of L.dashes) c.stroke(d);
			c.setLineDash([]);
		}
		c.stroke(L.nodes);
		if (L.labels.length) {
			labelFont ||= fontOf(getComputedStyle(L.base.querySelector('.g-label') ?? L.el));
			c.font = labelFont;
			c.textBaseline = 'alphabetic';
			for (const lb of L.labels) {
				if (lb.x < x0 - 160 || lb.x > x1 + 160 || lb.y < y0 - 160 || lb.y > y1 + 160) continue;
				c.textAlign = lb.align;
				if (lb.rotate) {
					c.save();
					c.translate(lb.x, lb.y);
					c.rotate((lb.rotate * Math.PI) / 180);
					c.fillText(lb.text, 0, 0);
					c.restore();
				} else c.fillText(lb.text, lb.x, lb.y);
			}
		}
		// The big words' outlines, each letter where the page has it now (a
		// marquee's words share one carrier: its transform is read once a frame).
		const moved = new Map<HTMLElement, Pt>();
		for (const w of L.words) {
			let at = moved.get(w.carrier);
			if (!at) moved.set(w.carrier, (at = shift(w.carrier)));
			const [ox, oy] = at;
			c.font = w.font;
			c.lineWidth = 1.25;
			c.textAlign = 'left';
			c.textBaseline = 'alphabetic';
			for (const g of w.glyphs) {
				const gx = g.x + ox;
				const gy = g.y + oy;
				if (gx < x0 - w.size || gx > x1 + w.size * 0.2 || gy < y0 - w.size * 0.4 || gy > y1 + w.size) continue;
				c.strokeText(g.ch, gx, gy);
			}
		}
		// Words printed as screens: their dots, cut out to their letters on the
		// scratch canvas (the same size and place as the light's), then added.
		for (const sw of L.screened) {
			const near = sw.glyphs.filter((g) => g.x < x1 + 8 && g.x + sw.size > x0 - 8 && g.y - sw.size < y1 && g.y + sw.size * 0.3 > y0);
			if (!near.length) continue;
			const s = (lt.scratch ??= document.createElement('canvas'));
			if (s.width !== lt.canvas.width || s.height !== lt.canvas.height) {
				s.width = lt.canvas.width;
				s.height = lt.canvas.height;
			}
			const sc = s.getContext('2d')!;
			sc.setTransform(1, 0, 0, 1, 0, 0);
			sc.globalCompositeOperation = 'source-over';
			sc.clearRect(0, 0, s.width, s.height);
			sc.setTransform(dpr, 0, 0, dpr, -bx * dpr, -by * dpr);
			sc.font = sw.font;
			sc.textAlign = 'left';
			sc.textBaseline = 'alphabetic';
			sc.fillStyle = '#fff';
			for (const g of near) sc.fillText(g.ch, g.x, g.y);
			sc.globalCompositeOperation = 'source-in';
			const pat = tile(lt, sw.pitch, sw.r, sc);
			const n = Math.max(4, Math.round(sw.pitch * dpr));
			pat.setTransform(new DOMMatrix().translate(sw.ox, sw.oy).scale(sw.pitch / n));
			sc.fillStyle = pat;
			sc.fillRect(x0, y0, side, side);
			c.save();
			c.setTransform(1, 0, 0, 1, 0, 0);
			c.drawImage(s, 0, 0);
			c.restore();
		}
		// The HDR core sees the same ground.
		lt.hot?.mask(lt.canvas);

		// Its colours, turning round the light...
		const inks = dark ? INKS.dark : INKS.light;
		c.globalCompositeOperation = 'source-in';
		const cg = c.createConicGradient(turn, x, y);
		inks.forEach((ink, i) => cg.addColorStop(i / inks.length, ink));
		cg.addColorStop(1, inks[0]);
		c.fillStyle = cg;
		c.fillRect(x0 - 1, y0 - 1, side + 2, side + 2);
		// ...full at the middle, then falling off slowly.
		c.globalCompositeOperation = 'destination-in';
		const f = c.createRadialGradient(x, y, 0, x, y, r);
		f.addColorStop(0, `rgba(0,0,0,${a})`);
		f.addColorStop(0.2, `rgba(0,0,0,${a})`);
		f.addColorStop(0.42, `rgba(0,0,0,${0.78 * a})`);
		f.addColorStop(0.64, `rgba(0,0,0,${0.34 * a})`);
		f.addColorStop(REACH, 'rgba(0,0,0,0)');
		c.fillStyle = f;
		c.fillRect(x0 - 1, y0 - 1, side + 2, side + 2);
		c.globalCompositeOperation = 'source-over';
		lt.hot?.draw({ x: (x - bx) * dpr, y: (y - by) * dpr, r: r * CORE * dpr, a });
	}

	if (lit) {
		window.addEventListener(
			'pointermove',
			(e) => {
				if (e.pointerType === 'touch') return;
				px = e.clientX;
				py = e.clientY;
				movedAt = performance.now();
				kick();
			},
			{ passive: true },
		);
		document.addEventListener('mouseout', (e) => {
			if (e.relatedTarget) return;
			px = py = -1e5;
			kick();
		});
		// Scrolling moves the page under a resting pointer: the light stays with it.
		window.addEventListener(
			'scroll',
			() => {
				if (px < -1e4) return;
				movedAt = performance.now();
				kick();
			},
			{ passive: true },
		);
		hdr.addEventListener('change', () => {
			for (const L of layers) {
				L.light?.hot?.dispose();
				L.light?.canvas.remove();
				L.light = null;
			}
			kick();
		});
	}

	// ---------------------------------------------------------------- upkeep

	const io = new IntersectionObserver(
		(entries) => {
			for (const en of entries) {
				const L = layers.find((l) => l.el === en.target);
				if (!L) continue;
				L.visible = en.isIntersecting;
				if (L.visible && !L.drawn) drawIn(L);
			}
		},
		{ rootMargin: '0px 0px -8% 0px' },
	);

	let timer = 0;
	const soon = () => {
		clearTimeout(timer);
		timer = window.setTimeout(() => {
			dpr = Math.min(2, window.devicePixelRatio || 1);
			buildAll();
		}, 140);
	};
	let ready = false;
	const sizes = new WeakMap<Element, string>();
	const ro = new ResizeObserver((entries) => {
		if (!ready) return;
		for (const en of entries) {
			const key = `${Math.round(en.contentRect.width)}x${Math.round(en.contentRect.height)}`;
			if (sizes.get(en.target) === key) continue;
			sizes.set(en.target, key);
			soon();
		}
	});

	(document.fonts?.ready ?? Promise.resolve()).then(() => {
		buildAll();
		ready = true;
		for (const L of layers) {
			sizes.set(L.el, `${Math.round(L.el.clientWidth)}x${Math.round(L.el.clientHeight)}`);
			ro.observe(L.el);
			io.observe(L.el);
		}
	});
	window.addEventListener('resize', soon);

	return {
		refresh(el) {
			const L = layers.find((l) => l.el === el);
			if (L) build(L, true);
			else soon();
		},
		trace(el, key) {
			const L = layers.find((l) => l.el === el);
			if (!L || reduced) return;
			for (const d of L.keyed.get(key) ?? []) {
				const t = document.createElementNS(NS, 'path');
				t.setAttribute('d', d);
				t.setAttribute('class', 'g g-trace');
				t.setAttribute('pathLength', '1');
				L.base.append(t);
				t.animate(
					[
						{ strokeDashoffset: 1, opacity: 1, offset: 0 },
						{ strokeDashoffset: 0, opacity: 1, offset: 0.6 },
						{ strokeDashoffset: 0, opacity: 0, offset: 1 },
					],
					{ duration: 1100, easing: 'cubic-bezier(0.22, 1, 0.36, 1)' },
				).finished.then(() => t.remove(), () => t.remove());
			}
		},
	};
}
