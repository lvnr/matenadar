/**
 * A line of type printed in full colour, as a press prints a picture: four
 * screens of dots (cyan at 15°, magenta at 75°, yellow at 0°, black at 45°),
 * each dot as big as its ink is heavy there, so the colour runs from a deep
 * blue through violet and magenta to a red-orange across the line, and up
 * close the dots make rosettes. The plates are drawn once into four images
 * and laid over each other as the line's own backgrounds, multiplied (on a
 * dark page, screened), and cut to its letters with `background-clip: text`,
 * so they sit exactly in the type the page set and travel with it.
 *
 * Seen for the first time, the plates come into register, from a little out.
 */

type Field = (u: number, v: number) => number;

interface Plate {
	angle: number;
	cover: Field;
	/** Out of register by this much (px) before they come in. */
	off: [number, number];
}

const smooth = (a: number, b: number, x: number) => {
	const t = Math.min(1, Math.max(0, (x - a) / (b - a)));
	return t * t * (3 - 2 * t);
};

// The colour across the line (u from its first letter to its last, v from
// its top to its foot): a blue, violet, magenta, an orange. No plate goes much
// past three quarters, so the dots stay dots, paper between them, and the
// rosettes show; a touch of black deepens the blue end and the letters' feet.
const C: Field = (u) => 0.05 + 0.72 * (1 - smooth(0.25, 0.7, u));
const M: Field = (u) => 0.4 + 0.36 * smooth(0.05, 0.45, u) - 0.1 * smooth(0.7, 1, u);
const Y: Field = (u) => 0.04 + 0.74 * smooth(0.42, 0.92, u);
const K: Field = (u, v) => 0.12 * (1 - smooth(0, 0.45, u)) + 0.08 * smooth(0.5, 1, v);

const PLATES: Plate[] = [
	{ angle: 15, cover: C, off: [-7, 3] },
	{ angle: 75, cover: M, off: [6, -4] },
	{ angle: 0, cover: Y, off: [3, 6] },
	{ angle: 45, cover: K, off: [-2, -3] },
];
const INKS = {
	light: ['#00a3e0', '#e5007d', '#ffd200', '#0b0b0d'],
	// On a dark page the plates are light, and screened: black has no place.
	dark: ['#00d2f5', '#ff3aa8', '#ffe23a', ''],
};

export function mountHalftone(el: HTMLElement, { reduced }: { reduced: boolean }) {
	let key = '';
	let urls: string[] = [];
	let seen = false;
	let shown = false;

	function plate(w: number, h: number, dpr: number, pitch: number, ink: string, p: Plate, text: { x: number; y: number; w: number; h: number }) {
		const canvas = document.createElement('canvas');
		canvas.width = Math.ceil(w * dpr);
		canvas.height = Math.ceil(h * dpr);
		const c = canvas.getContext('2d')!;
		c.setTransform(dpr, 0, 0, dpr, 0, 0);
		c.fillStyle = ink;
		c.beginPath();
		const a = (p.angle * Math.PI) / 180;
		const ca = Math.cos(a);
		const sa = Math.sin(a);
		const cx = w / 2;
		const cy = h / 2;
		const n = Math.ceil(Math.hypot(w, h) / 2 / pitch) + 1;
		for (let i = -n; i <= n; i++) {
			for (let j = -n; j <= n; j++) {
				const x = cx + (i * ca - j * sa) * pitch;
				const y = cy + (i * sa + j * ca) * pitch;
				if (x < text.x - pitch || x > text.x + text.w + pitch || y < -pitch || y > h + pitch) continue;
				const u = Math.min(1, Math.max(0, (x - text.x) / text.w));
				const v = Math.min(1, Math.max(0, (y - text.y) / text.h));
				const cov = p.cover(u, v);
				if (cov < 0.02) continue;
				// The dot's area is the ink's share of its cell.
				const r = pitch * Math.sqrt(cov / Math.PI);
				c.moveTo(x + r, y);
				c.arc(x, y, r, 0, Math.PI * 2);
			}
		}
		c.fill();
		return new Promise<string>((done) => canvas.toBlob((b) => done(b ? URL.createObjectURL(b) : ''), 'image/png'));
	}

	async function print() {
		const dark = document.documentElement.dataset.theme === 'dark';
		// Its box as laid out, before any drift moves it.
		const w = el.offsetWidth;
		const h = el.offsetHeight;
		if (!w || !h) return;
		const k = `${w}x${h}/${dark}`;
		if (k === key) return;
		key = k;
		const dpr = Math.min(2, window.devicePixelRatio || 1);
		const cs = getComputedStyle(el);
		const fs = parseFloat(cs.fontSize);
		const pitch = Math.min(9, Math.max(4.5, fs * 0.036));
		// Where the letters are in the box: the colour runs across them, not the box.
		const range = document.createRange();
		range.selectNodeContents(el);
		const tr = range.getBoundingClientRect();
		const er = el.getBoundingClientRect();
		const scale = er.width / w || 1;
		const text = { x: (tr.left - er.left) / scale, y: (tr.top - er.top) / scale, w: tr.width / scale || w, h: tr.height / scale || h };
		const inks = dark ? INKS.dark : INKS.light;
		const made = await Promise.all(PLATES.map((p, i) => (inks[i] ? plate(w, h, dpr, pitch, inks[i], p, text) : Promise.resolve(''))));
		if (k !== key) return;
		for (const u of urls) URL.revokeObjectURL(u);
		urls = made.filter(Boolean);
		el.style.backgroundImage = urls.map((u) => `url(${u})`).join(', ');
		el.style.backgroundSize = `${w}px ${h}px`;
		el.style.backgroundBlendMode = dark ? 'screen' : 'multiply';
		el.classList.add('is-printed');
		if (seen && !shown) register();
	}

	/** The plates come in from a little out of register. */
	function register() {
		shown = true;
		if (reduced) return;
		const live = PLATES.filter((_, i) => (document.documentElement.dataset.theme === 'dark' ? INKS.dark : INKS.light)[i]);
		const from = live.map((p) => `${p.off[0]}px ${p.off[1]}px`).join(', ');
		const to = live.map(() => '0px 0px').join(', ');
		el.animate([{ backgroundPosition: from }, { backgroundPosition: to }], { duration: 1500, delay: 150, easing: 'cubic-bezier(0.22, 1, 0.36, 1)', fill: 'backwards' });
	}

	const io = new IntersectionObserver(
		([e]) => {
			if (!e.isIntersecting) return;
			io.disconnect();
			seen = true;
			if (key && !shown) register();
		},
		{ threshold: 0.4 },
	);
	io.observe(el);

	let timer = 0;
	const again = () => {
		clearTimeout(timer);
		timer = window.setTimeout(print, 160);
	};
	new ResizeObserver(again).observe(el);
	new MutationObserver(again).observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });
	(document.fonts?.ready ?? Promise.resolve()).then(print);
}
