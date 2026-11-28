/**
 * The hero's Մ: the mark's geometry printed as a halftone, one dot per
 * screen cell, in three plates (cyan, magenta, yellow) that multiply to
 * black when they are in register. On a dark screen they are light, and
 * add up to white. The pointer pushes the dots from anywhere in the hero,
 * through a wide, soft field; moved fast, it also scatters them, each dot
 * thrown its own way. They spring home, and the plates drift apart while
 * they move, as a misregistered print does.
 *
 * A press is a drop on water: the dots under it sink while it is held, and
 * let go, two or three rings run out across the hero, lifting the dots as
 * they pass (each swells on a crest and shrinks in a trough) and showing
 * faintly as hairlines of their own.
 *
 * From the arm's end runs the mark's editing handle, drawn as an editor
 * draws one, at the screen's scale rather than the glyph's. It can be taken
 * hold of: the arm is a curve whose end follows the handle, so pulling it
 * bends the arm, the dots running after their new places; let go, it springs
 * back and the arm rings down.
 *
 * The canvas covers the whole hero, so nothing the dots or the rings do is
 * cut off at the glyph's box; only what was drawn last frame is cleared.
 *
 * Geometry is on the mark's 100-unit grid: stems at x 22.5 and 64.5, the
 * bowl a half circle of radius 21 about (43.5, 58), the arm at y 21 to x
 * 78, one 14-unit stroke throughout; the handle's square at (94, 21).
 */

type Part = 'left stem' | 'bowl' | 'right stem' | 'arm';

interface Dot {
	/** Where it rests, in grid units. */
	gx: number;
	gy: number;
	/** Along the arm (0 at the corner, 1 at its end), across it, and how far a bend takes it. */
	s: number;
	n: number;
	w: number;
	/** Home, in canvas px: where it rests, or where the bent arm puts it. */
	hx: number;
	hy: number;
	x: number;
	y: number;
	vx: number;
	vy: number;
	r: number;
	delay: number;
	/** The dot's own heading and strength when the pointer scatters it. */
	a: number;
	j: number;
	/** This frame's place and size, after the water has had its say. */
	px: number;
	py: number;
	k: number;
}

interface Drop {
	x: number;
	y: number;
	t: number;
	amp: number;
}

const T = 7; // half the stroke
// The arm as a quadratic curve from the corner (K) through its control point
// (C) to its end (E): straight at rest, the control half way along.
const KX = 64.5;
const KY = 21;
const CX = 71.25;
const CY = 21;
const EX = 78;
// The handle's square at rest, and how far its bar runs from the arm's end.
const HX = 94;
const HY = 21;
const BAR = 16;
/** How far the handle can be pulled, in grid units; past that it gives less and less. */
const REACH = 30;
/** The handle's square and the arm's anchor, CSS px: an editor's sizes, not the glyph's. */
const SQUARE = 13;
const ANCHOR = 6;
/** When the handle comes out, seconds after the dots set off. */
const HANDLE_AT = 1.45;
/** Drops at once; the oldest goes first. */
const DROPS = 4;

function box(px: number, py: number, cx: number, cy: number, hx: number, hy: number) {
	const qx = Math.abs(px - cx) - hx;
	const qy = Math.abs(py - cy) - hy;
	return Math.hypot(Math.max(qx, 0), Math.max(qy, 0)) + Math.min(Math.max(qx, qy), 0);
}

/** Signed distance to each part of the glyph, in grid units (negative inside). */
function parts(x: number, y: number): [Part, number][] {
	const bowl = Math.max(Math.abs(Math.hypot(x - 43.5, y - 58) - 21) - T, 58 - y);
	return [
		['left stem', box(x, y, 22.5, 36, T, 22)],
		['bowl', bowl],
		['right stem', box(x, y, 64.5, 36, T, 22)],
		['arm', box(x, y, 67.75, 21, 10.25, T)],
	];
}

function sdf(x: number, y: number) {
	let d = Infinity;
	for (const [, v] of parts(x, y)) d = Math.min(d, v);
	return d;
}

export function partAt(x: number, y: number): Part | null {
	let best: Part | null = null;
	let d = 1.2;
	for (const [p, v] of parts(x, y)) {
		if (v < d) {
			d = v;
			best = p;
		}
	}
	return best;
}

export interface GlyphOptions {
	/** The glyph's square: the canvas covers the hero, the glyph sits here in it. */
	box: HTMLElement;
	/** Called with the pointer in grid units and what is under it. */
	onPoint?: (x: number, y: number, what: string | null) => void;
	reduced?: boolean;
	/** Where the pointer moves the dots: the whole hero, not just the glyph. */
	area?: HTMLElement | null;
}

export function mountGlyph(canvas: HTMLCanvasElement, opts: GlyphOptions) {
	const ctx = canvas.getContext('2d', { alpha: true });
	if (!ctx) return () => {};
	let dots: Dot[] = [];
	let arm: Dot[] = [];
	let size = 0; // css px for 100 units
	let ox = 0; // the glyph's square in the canvas, css px
	let oy = 0;
	let cw = 0;
	let ch = 0;
	let dpr = 1;
	let pitch = 1.5; // screen cell, in grid units
	let dark = document.documentElement.dataset.theme === 'dark';
	let paper = '#fff';
	let running = false;
	let visible = true;
	let raf = 0;
	let last = 0;
	let born = 0;
	let moved = 0;
	const pointer = { x: -1e4, y: -1e4, px: -1e4, py: -1e4, vx: 0, vy: 0, inside: false };
	// The water: drops running out, and a press being held.
	const drops: Drop[] = [];
	let press: { x: number; y: number; t: number; id: number } | null = null;
	// The handle: its offset from rest (grid units), its velocity, and whether it is held.
	const handle = { dx: 0, dy: 0, vx: 0, vy: 0, held: false, hot: false, id: -1, gx: 0, gy: 0, sx: -1e4, sy: -1e4 };
	// The arm's end and the handle where they are drawn this frame (grid units), and the bar's direction.
	const end = { x: EX, y: 21, hx: HX, hy: HY, ux: 1, uy: 0 };
	let bentAt = '';
	// What was drawn last frame, in canvas px, to clear.
	let dirty: [number, number, number, number] | null = null;

	const host = opts.area || canvas.parentElement || canvas;

	function layout() {
		const rect = canvas.getBoundingClientRect();
		const g = opts.box.getBoundingClientRect();
		cw = rect.width;
		ch = rect.height;
		size = Math.min(g.width, g.height);
		ox = g.left - rect.left + (g.width - size) / 2;
		oy = g.top - rect.top + (g.height - size) / 2;
		// The canvas is as big as the hero: keep its backing store within reason.
		dpr = Math.min(window.devicePixelRatio || 1, 2, Math.sqrt(7.5e6 / Math.max(1, cw * ch)));
		canvas.width = Math.round(cw * dpr);
		canvas.height = Math.round(ch * dpr);
		dirty = null;
		paper = getComputedStyle(document.documentElement).getPropertyValue('--mt-bg').trim() || (dark ? '#09090b' : '#fff');
		// Fewer, larger dots on small screens.
		pitch = size < 380 ? 2.1 : size < 560 ? 1.75 : 1.5;
		const ang = Math.PI / 4; // the key plate's screen angle
		const ca = Math.cos(ang);
		const sa = Math.sin(ang);
		const next: Dot[] = [];
		for (let i = -110; i <= 110; i++) {
			for (let j = -110; j <= 110; j++) {
				const u = i * pitch;
				const v = j * pitch;
				const gx = 50 + u * ca - v * sa;
				const gy = 50 + u * sa + v * ca;
				if (gx < 8 || gx > 92 || gy < 8 || gy > 92) continue;
				// Ink coverage across a soft edge, as a scanned stroke would have.
				const cov = Math.min(1, Math.max(0, 0.5 - sdf(gx, gy) / 2.6));
				if (cov <= 0.02) continue;
				const hx = ox + (gx / 100) * size;
				const hy = oy + (gy / 100) * size;
				// The top of the right stem and the arm go with a bend; below the arm, less and less.
				const w = gx > KX && gy < 36 ? (gy <= 28 ? 1 : Math.max(0, 1 - (gy - 28) / 8)) : 0;
				next.push({
					gx,
					gy,
					s: (gx - KX) / (EX - KX),
					n: gy - 21,
					w,
					hx,
					hy,
					x: hx,
					y: hy,
					vx: 0,
					vy: 0,
					r: Math.sqrt(cov) * pitch * 0.47 * (size / 100),
					delay: gx / 100,
					a: Math.random() * Math.PI * 2,
					j: 0.55 + Math.random() * 0.9,
					px: hx,
					py: hy,
					k: 1,
				});
			}
		}
		if (!dots.length && !opts.reduced) {
			// The first pass: dots arrive from scattered positions, left to right.
			for (const d of next) {
				const a = Math.random() * Math.PI * 2;
				const k = 30 + Math.random() * 120;
				d.x = d.hx + Math.cos(a) * k;
				d.y = d.hy + Math.sin(a) * k;
			}
			born = performance.now();
		} else if (dots.length === next.length) {
			// Laid out again (a resize): the dots keep their motion.
			for (let i = 0; i < next.length; i++) {
				next[i].x = next[i].hx + (dots[i].x - dots[i].hx);
				next[i].y = next[i].hy + (dots[i].y - dots[i].hy);
				next[i].vx = dots[i].vx;
				next[i].vy = dots[i].vy;
			}
		}
		dots = next;
		arm = dots.filter((d) => d.w > 0);
		bentAt = '';
		bend();
		draw(performance.now());
	}

	function colors() {
		return dark
			? { mode: 'screen' as GlobalCompositeOperation, inks: ['#00e5ff', '#ff2fb0', '#ffe600'], spot: '#7b89ff' }
			: { mode: 'multiply' as GlobalCompositeOperation, inks: ['#00a3e0', '#e5007d', '#ffd200'], spot: '#2f45ff' };
	}

	/** Puts the arm's end on the line from its control point through the handle, and the arm's dots on the curve. */
	function bend() {
		const key = `${handle.dx.toFixed(3)},${handle.dy.toFixed(3)}`;
		if (key === bentAt) return;
		bentAt = key;
		const hx = HX + handle.dx;
		const hy = HY + handle.dy;
		let ux = hx - CX;
		let uy = hy - CY;
		const len = Math.hypot(ux, uy) || 1;
		ux /= len;
		uy /= len;
		const l = Math.min(BAR, len * 0.7);
		const ex = hx - ux * l;
		const ey = hy - uy * l;
		Object.assign(end, { x: ex, y: ey, hx, hy, ux, uy });
		const k = size / 100;
		for (const d of arm) {
			const s = d.s;
			let bx: number;
			let by: number;
			let tx: number;
			let ty: number;
			if (s <= 1) {
				const m = 1 - s;
				bx = m * m * KX + 2 * s * m * CX + s * s * ex;
				by = m * m * KY + 2 * s * m * CY + s * s * ey;
				tx = 2 * m * (CX - KX) + 2 * s * (ex - CX);
				ty = 2 * m * (CY - KY) + 2 * s * (ey - CY);
			} else {
				// Past the end (the soft edge of its cut): straight on along the tangent.
				tx = 2 * (ex - CX);
				ty = 2 * (ey - CY);
				bx = ex + (s - 1) * tx;
				by = ey + (s - 1) * ty;
			}
			const tl = Math.hypot(tx, ty) || 1;
			const gx = bx - (d.n * ty) / tl;
			const gy = by + (d.n * tx) / tl;
			d.hx = ox + (d.gx + (gx - d.gx) * d.w) * k;
			d.hy = oy + (d.gy + (gy - d.gy) * d.w) * k;
		}
	}

	/** The water's height at a point now, and the way it pushes (unit vector from the nearest drop). */
	function water(x: number, y: number, now: number, out: { h: number; ux: number; uy: number }) {
		let h = 0;
		let ux = 0;
		let uy = 0;
		const lam = size * 0.085;
		const v = size * 0.62;
		for (const p of drops) {
			const t = (now - p.t) / 1000;
			const dx = x - p.x;
			const dy = y - p.y;
			const d = Math.hypot(dx, dy) || 1;
			const u = d - v * t; // from the front: negative behind it
			const env = Math.exp(-0.5 * ((u + 1.3 * lam) / (0.85 * lam)) ** 2);
			// Where it fell, a dip that fills again at once.
			const dip = -0.9 * Math.exp(-0.5 * (d / (0.5 * lam)) ** 2) * Math.exp(-t / 0.14);
			const a = p.amp * Math.exp(-t / 0.95) * Math.min(1, t / 0.06) / Math.sqrt(1 + d / (0.25 * size));
			const hh = a * (env * Math.sin((2 * Math.PI * u) / lam) + dip);
			if (Math.abs(hh) < 1e-4) continue;
			h += hh;
			ux += (dx / d) * hh;
			uy += (dy / d) * hh;
		}
		if (press) {
			// A finger on the surface: the dots round it sink, and lean in.
			const t = Math.min(1, (now - press.t) / 520);
			const dx = x - press.x;
			const dy = y - press.y;
			const d = Math.hypot(dx, dy) || 1;
			const g = Math.exp(-0.5 * (d / (size * 0.09)) ** 2) * t * 0.55;
			h -= g;
			ux -= (dx / d) * g;
			uy -= (dy / d) * g;
		}
		out.h = h;
		out.ux = ux;
		out.uy = uy;
	}

	function step(dt: number, now: number) {
		// A wide field with a gentle push.
		const R = size * 0.6;
		const sp = Math.min(1, Math.hypot(pointer.vx, pointer.vy) / 2600);
		const push = size * 9.5 * (0.6 + 0.9 * sp);
		// Speed also scatters: each dot is thrown along its own heading.
		const scatter = size * 18 * sp * sp;
		const t = now / 1000;
		const k = 120; // spring
		const c = 13; // damping
		let energy = 0;
		const age = (now - born) / 1000;
		// The handle: on a spring unless held.
		if (!handle.held) {
			handle.vx += (-170 * handle.dx - 9 * handle.vx) * dt;
			handle.vy += (-170 * handle.dy - 9 * handle.vy) * dt;
			handle.dx += handle.vx * dt;
			handle.dy += handle.vy * dt;
			if (Math.abs(handle.dx) + Math.abs(handle.dy) + Math.abs(handle.vx) + Math.abs(handle.vy) < 0.004) handle.dx = handle.dy = handle.vx = handle.vy = 0;
		}
		bend();
		for (const d of dots) {
			if (age < d.delay * 0.9) continue;
			let ax = -k * (d.x - d.hx) - c * d.vx;
			let ay = -k * (d.y - d.hy) - c * d.vy;
			if (pointer.inside && !handle.held) {
				const dx = d.x - pointer.x;
				const dy = d.y - pointer.y;
				const dist = Math.hypot(dx, dy) || 1;
				if (dist < R) {
					const fall = (1 - dist / R) ** 2;
					const f = fall * push;
					ax += (dx / dist) * f - (dy / dist) * f * 0.2;
					ay += (dy / dist) * f + (dx / dist) * f * 0.2;
					if (scatter > 0) {
						const h = d.a + t * 2.4 * d.j;
						ax += Math.cos(h) * scatter * fall * d.j;
						ay += Math.sin(h) * scatter * fall * d.j;
					}
				}
			}
			d.vx += ax * dt;
			d.vy += ay * dt;
			d.x += d.vx * dt;
			d.y += d.vy * dt;
			energy += Math.abs(d.vx) + Math.abs(d.vy) + Math.abs(d.x - d.hx) + Math.abs(d.y - d.hy);
		}
		// A drop is gone once its rings have run off the hero or died away.
		for (let i = drops.length - 1; i >= 0; i--) {
			const tt = (now - drops[i].t) / 1000;
			if (tt > 4.2 || size * 0.62 * tt - size * 0.4 > Math.hypot(cw, ch)) drops.splice(i, 1);
		}
		return energy / Math.max(1, dots.length);
	}

	const wv = { h: 0, ux: 0, uy: 0 };

	function draw(now: number) {
		const { mode, inks, spot } = colors();
		const c = ctx!;
		c.setTransform(dpr, 0, 0, dpr, 0, 0);
		c.globalCompositeOperation = 'source-over';
		// Clear what was drawn last frame, no more.
		if (dirty) c.clearRect(dirty[0] - 2, dirty[1] - 2, dirty[2] - dirty[0] + 4, dirty[3] - dirty[1] + 4);
		else c.clearRect(0, 0, cw, ch);
		let x0 = Infinity;
		let y0 = Infinity;
		let x1 = -Infinity;
		let y1 = -Infinity;
		const age = (now - born) / 1000;
		const breathe = opts.reduced || !running ? 0 : now / 1000;
		const wet = drops.length > 0 || press !== null;
		const lift = size * 0.0125;
		// Where each dot is this frame, and how big: the ripples move and swell them.
		for (const d of dots) {
			const show = opts.reduced ? 1 : Math.min(1, Math.max(0, (age - d.delay * 0.9) / 0.35));
			const wave = 1 + 0.07 * Math.sin(breathe * 1.3 + d.hx * 0.018 + d.hy * 0.011);
			let x = d.x;
			let y = d.y;
			let k = show * wave;
			if (wet && show > 0) {
				water(x, y, now, wv);
				if (wv.h) {
					x += wv.ux * lift;
					y += wv.uy * lift;
					k *= Math.max(0.35, 1 + 0.42 * wv.h);
				}
			}
			d.px = x;
			d.py = y;
			d.k = k;
			// The plates' offsets run ahead of and behind a moving dot: keep them inside what gets cleared.
			const r = d.r * k + 3 + (Math.abs(d.vx) + Math.abs(d.vy)) * 0.026;
			if (k > 0) {
				if (x - r < x0) x0 = x - r;
				if (y - r < y0) y0 = y - r;
				if (x + r > x1) x1 = x + r;
				if (y + r > y1) y1 = y + r;
			}
		}
		c.globalCompositeOperation = mode;
		// Each plate is offset along the dot's motion: cyan behind, magenta
		// ahead, yellow across. In register when the dot is still.
		const shifts = [
			[-0.022, 0],
			[0.022, 0],
			[0, 0.026],
		];
		for (let p = 0; p < 3; p++) {
			c.fillStyle = inks[p];
			c.beginPath();
			const [sa, sb] = shifts[p];
			for (const d of dots) {
				if (d.k <= 0) continue;
				const r = d.r * d.k;
				const x = d.px + d.vx * sa - d.vy * sb;
				const y = d.py + d.vy * sa + d.vx * sb;
				c.moveTo(x + r, y);
				c.arc(x, y, r, 0, Math.PI * 2);
			}
			c.fill();
		}
		c.globalCompositeOperation = 'source-over';
		// The rings, faintly: a hairline on each crest.
		if (drops.length) {
			const lam = size * 0.085;
			const v = size * 0.62;
			c.lineWidth = 1;
			c.strokeStyle = spot;
			for (const p of drops) {
				const t = (now - p.t) / 1000;
				const a = p.amp * Math.exp(-t / 0.95) * Math.min(1, t / 0.06);
				for (let n = 0; n < 4; n++) {
					const u = 0.25 * lam - n * lam;
					const rr = v * t + u;
					if (rr <= 1) continue;
					const env = Math.exp(-0.5 * ((u + 1.3 * lam) / (0.85 * lam)) ** 2);
					const alpha = (0.62 * a * env) / Math.sqrt(1 + rr / (0.3 * size));
					if (alpha < 0.012) continue;
					c.globalAlpha = Math.min(0.5, alpha);
					c.beginPath();
					c.arc(p.x, p.y, rr, 0, Math.PI * 2);
					c.stroke();
					x0 = Math.min(x0, p.x - rr - 2);
					y0 = Math.min(y0, p.y - rr - 2);
					x1 = Math.max(x1, p.x + rr + 2);
					y1 = Math.max(y1, p.y + rr + 2);
				}
			}
			c.globalAlpha = 1;
		}
		// The handle: a hairline from the arm's end to a small square, comes out once the dots are home.
		const out = opts.reduced ? 1 : Math.min(1, Math.max(0, (age - HANDLE_AT) / 0.55));
		if (out > 0) {
			const k = size / 100;
			// Springing out of the arm's end, a little past and back.
			const e = 1 - Math.pow(1 - out, 3);
			const grow = out < 1 ? e + Math.sin(out * Math.PI) * 0.12 : 1;
			const ex = ox + end.x * k;
			const ey = oy + end.y * k;
			const hx = ex + (ox + end.hx * k - ex) * grow;
			const hy = ey + (oy + end.hy * k - ey) * grow;
			const half = SQUARE / 2;
			const tt = half / Math.max(Math.abs(end.ux), Math.abs(end.uy), 1e-3);
			c.globalAlpha = Math.min(1, out * 1.6);
			c.strokeStyle = spot;
			c.lineWidth = 1.25;
			c.beginPath();
			c.moveTo(ex, ey);
			c.lineTo(hx - end.ux * tt, hy - end.uy * tt);
			c.stroke();
			// The arm's end, as the selected point.
			c.fillStyle = paper;
			c.lineWidth = 1.25;
			c.fillRect(ex - ANCHOR / 2, ey - ANCHOR / 2, ANCHOR, ANCHOR);
			c.strokeRect(ex - ANCHOR / 2 + 0.5, ey - ANCHOR / 2 + 0.5, ANCHOR - 1, ANCHOR - 1);
			// The handle's square: filled when it is pointed at or held.
			c.fillStyle = handle.hot || handle.held ? spot : paper;
			c.lineWidth = 1.5;
			c.fillRect(hx - half, hy - half, SQUARE, SQUARE);
			c.strokeRect(hx - half + 0.75, hy - half + 0.75, SQUARE - 1.5, SQUARE - 1.5);
			c.globalAlpha = 1;
			handle.sx = hx;
			handle.sy = hy;
			x0 = Math.min(x0, ex - 6, hx - half - 3);
			y0 = Math.min(y0, ey - 6, hy - half - 3);
			x1 = Math.max(x1, ex + 6, hx + half + 3);
			y1 = Math.max(y1, ey + 6, hy + half + 3);
		}
		dirty = x0 < x1 ? [Math.max(0, x0), Math.max(0, y0), Math.min(cw, x1), Math.min(ch, y1)] : null;
	}

	function frame(now: number) {
		raf = 0;
		const dt = Math.min(0.033, (now - (last || now)) / 1000 || 0.016);
		last = now;
		// Pointer velocity, smoothed.
		const ivx = (pointer.x - pointer.px) / Math.max(dt, 0.001);
		const ivy = (pointer.y - pointer.py) / Math.max(dt, 0.001);
		pointer.vx += (ivx - pointer.vx) * 0.35;
		pointer.vy += (ivy - pointer.vy) * 0.35;
		pointer.px = pointer.x;
		pointer.py = pointer.y;
		// Two substeps keep the springs steady at low frame rates.
		step(dt / 2, now);
		const energy = step(dt / 2, now);
		draw(now);
		// At rest, stop drawing until something moves again.
		const handleOut = (now - born) / 1000 < HANDLE_AT + 0.6;
		const handleStill = !handle.held && handle.dx === 0 && handle.dy === 0;
		const settled = !drops.length && !press && handleStill && !handleOut && energy < 0.02 && now - born > 2600 && (!pointer.inside || now - moved > 500);
		if (settled) {
			running = false;
			draw(now);
		}
		if (running && visible) raf = requestAnimationFrame(frame);
	}

	function start() {
		if (opts.reduced) return draw(performance.now());
		running = true;
		if (!raf && visible) {
			last = 0;
			raf = requestAnimationFrame(frame);
		}
	}

	function local(e: PointerEvent) {
		const rect = canvas.getBoundingClientRect();
		const cx = e.clientX - rect.left;
		const cy = e.clientY - rect.top;
		return { cx, cy, gx: ((cx - ox) / size) * 100, gy: ((cy - oy) / size) * 100 };
	}

	const onHandle = (cx: number, cy: number) => Math.max(Math.abs(cx - handle.sx), Math.abs(cy - handle.sy)) < SQUARE / 2 + 9;
	const setHot = (on: boolean) => {
		if (handle.hot === on) return;
		handle.hot = on;
		host.classList.toggle('is-handle', on || handle.held);
		start();
	};

	function move(e: PointerEvent) {
		const p = local(e);
		if (handle.held && e.pointerId === handle.id) {
			// Pulled: rubber-banded, so it can't be torn off.
			const ux = ((p.cx - handle.gx) / size) * 100;
			const uy = ((p.cy - handle.gy) / size) * 100;
			const d = Math.hypot(ux, uy) || 1;
			const r = (REACH * d) / (REACH + d);
			const nx = (ux / d) * r;
			const ny = (uy / d) * r;
			const dt = Math.max(0.008, (performance.now() - moved) / 1000);
			handle.vx = (nx - handle.dx) / dt;
			handle.vy = (ny - handle.dy) / dt;
			handle.dx = nx;
			handle.dy = ny;
			moved = performance.now();
			opts.onPoint?.(HX + handle.dx, HY + handle.dy, 'handle');
			start();
			return;
		}
		if (e.pointerType === 'touch') return;
		if (!pointer.inside) {
			pointer.px = p.cx;
			pointer.py = p.cy;
		}
		pointer.x = p.cx;
		pointer.y = p.cy;
		pointer.inside = true;
		moved = performance.now();
		if (press && e.pointerId === press.id) {
			press.x = p.cx;
			press.y = p.cy;
		}
		const hot = !opts.reduced && onHandle(p.cx, p.cy);
		setHot(hot);
		const near = p.gx > -12 && p.gx < 112 && p.gy > -12 && p.gy < 112;
		opts.onPoint?.(near ? p.gx : NaN, near ? p.gy : NaN, hot ? 'handle' : near ? partAt(p.gx, p.gy) : null);
		start();
	}
	function leave() {
		if (handle.held) return;
		pointer.inside = false;
		pointer.x = pointer.y = -1e4;
		setHot(false);
		opts.onPoint?.(NaN, NaN, null);
	}
	function down(e: PointerEvent) {
		if (opts.reduced || (e.pointerType === 'mouse' && e.button !== 0)) return;
		// Not when the press is meant for something: a link, a tab, the command.
		if ((e.target as Element).closest('a, button, input, [role="tab"], .install, .hero__lead')) return;
		const p = local(e);
		if (onHandle(p.cx, p.cy) && (performance.now() - born) / 1000 > HANDLE_AT) {
			e.preventDefault();
			host.setPointerCapture(e.pointerId);
			handle.held = true;
			handle.id = e.pointerId;
			// Measured from where the handle would be at rest, so it doesn't jump to the pointer.
			handle.gx = p.cx - (handle.dx / 100) * size;
			handle.gy = p.cy - (handle.dy / 100) * size;
			moved = performance.now();
			host.classList.add('is-handle', 'is-pulling');
			start();
			return;
		}
		press = { x: p.cx, y: p.cy, t: performance.now(), id: e.pointerId };
		start();
	}
	function up(e: PointerEvent) {
		if (handle.held && e.pointerId === handle.id) {
			handle.held = false;
			host.classList.remove('is-pulling');
			// Let go away from where the handle springs back to: no longer under the pointer.
			const p = local(e);
			handle.hot = e.pointerType !== 'touch' && Math.hypot(p.cx - handle.gx, p.cy - handle.gy) < SQUARE;
			host.classList.toggle('is-handle', handle.hot);
			// Let go with the speed it had, within reason, and it rings down.
			const sp = Math.hypot(handle.vx, handle.vy);
			if (sp > 260) {
				handle.vx *= 260 / sp;
				handle.vy *= 260 / sp;
			}
			start();
			return;
		}
		if (!press || e.pointerId !== press.id) return;
		// Held longer, a bigger drop; never a big one.
		const held = Math.min(1, (performance.now() - press.t) / 650);
		drops.push({ x: press.x, y: press.y, t: performance.now(), amp: 0.62 + 0.38 * held });
		if (drops.length > DROPS) drops.shift();
		press = null;
		start();
	}
	function cancel(e: PointerEvent) {
		if (handle.held && e.pointerId === handle.id) return up(e);
		if (press && e.pointerId === press.id) press = null;
	}
	host.addEventListener('pointermove', move, { passive: true });
	host.addEventListener('pointerleave', leave);
	host.addEventListener('pointerdown', down);
	host.addEventListener('pointerup', up);
	host.addEventListener('pointercancel', cancel);
	// A handle whose pointer went elsewhere without a pointerup is let go all the same.
	host.addEventListener('lostpointercapture', cancel);

	const ro = new ResizeObserver(() => layout());
	ro.observe(canvas);
	ro.observe(opts.box);
	const io = new IntersectionObserver(([entry]) => {
		visible = entry.isIntersecting;
		if (visible) start();
	});
	io.observe(canvas);
	const mo = new MutationObserver(() => {
		dark = document.documentElement.dataset.theme === 'dark';
		paper = getComputedStyle(document.documentElement).getPropertyValue('--mt-bg').trim() || (dark ? '#09090b' : '#fff');
		draw(performance.now());
	});
	mo.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });
	const vis = () => {
		visible = !document.hidden;
		if (visible) start();
	};
	document.addEventListener('visibilitychange', vis);

	layout();
	start();

	return () => {
		running = false;
		cancelAnimationFrame(raf);
		ro.disconnect();
		io.disconnect();
		mo.disconnect();
		document.removeEventListener('visibilitychange', vis);
		host.removeEventListener('pointermove', move);
		host.removeEventListener('pointerleave', leave);
		host.removeEventListener('pointerdown', down);
		host.removeEventListener('pointerup', up);
		host.removeEventListener('pointercancel', cancel);
		host.removeEventListener('lostpointercapture', cancel);
	};
}
