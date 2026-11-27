/**
 * The poster set one element at a time (components/landing/Build.astro).
 * Each step's JSON is the poster's own with its later elements left out,
 * written the way the file is (lib/jsonfmt.ts); the lines a step adds come
 * in as if typed, and the page the engine made of that step comes up over
 * the last. It plays by itself while in view, until someone picks a step.
 */
import { format } from '../lib/jsonfmt';
import { jsonLines } from '../lib/json-lines';

const STEP_MS = 2600;
const HOLD_MS = 5200;

export function mountBuild(section: HTMLElement, { reduced }: { reduced: boolean }) {
	const src = section.querySelector('[data-build-doc]')?.textContent;
	const code = section.querySelector<HTMLElement>('[data-build-code] code');
	const pre = section.querySelector<HTMLElement>('[data-build-code]');
	if (!src || !code || !pre) return;
	const doc = JSON.parse(src);
	const page = doc.content[0];
	const steps = [...section.querySelectorAll<HTMLButtonElement>('[data-step]')];
	const frames = [...section.querySelectorAll<HTMLImageElement>('[data-frame]')];
	const meta = section.querySelector<HTMLElement>('[data-build-meta]');
	const out = section.querySelector<HTMLElement>('[data-build-out]');
	const caption = section.querySelector<HTMLElement>('[data-build-caption]');
	const play = section.querySelector<HTMLButtonElement>('[data-build-play]');
	const playLabel = section.querySelector<HTMLElement>('[data-build-play-label]');

	// Every step's text, made once.
	const texts = steps.map((s) => format({ ...doc, content: [{ ...page, elements: page.elements.slice(0, Number(s.dataset.count)) }] }) + '\n');
	const lines = texts.map((t) => t.replace(/\n$/, '').split('\n'));

	let current = steps.findIndex((s) => s.getAttribute('aria-selected') === 'true');
	let playing = false;
	let timer = 0;
	let seen = false;

	/** The lines a step adds to the one before: what differs between the shared head and tail. */
	function added(i: number): [number, number] {
		if (i <= 0) return [0, lines[0].length];
		const a = lines[i - 1];
		const b = lines[i];
		let head = 0;
		while (head < a.length && head < b.length && a[head] === b[head]) head++;
		let tail = 0;
		while (tail < a.length - head && tail < b.length - head && a[a.length - 1 - tail] === b[b.length - 1 - tail]) tail++;
		return [head, b.length - tail];
	}

	function render(i: number, typed: boolean) {
		const [from, to] = typed ? added(i) : [0, 0];
		const ls = jsonLines(texts[i]);
		code!.innerHTML = ls
			.map((l, k) => {
				const fresh = k >= from && k < to;
				return `<span class="ln${fresh ? ' ln--new' : ''}"${fresh ? ` style="--i:${k - from}"` : ''}>${l.html}\n</span>`;
			})
			.join('');
		if (typed && to > from) {
			const first = code!.children[from] as HTMLElement | undefined;
			if (first) pre!.scrollTo({ top: Math.max(0, first.offsetTop - pre!.clientHeight * 0.3), behavior: reduced ? 'auto' : 'smooth' });
		} else if (!typed) pre!.scrollTop = 0;
	}

	function show(i: number, typed = true) {
		current = i;
		steps.forEach((s, k) => {
			const on = k === i;
			s.setAttribute('aria-selected', String(on));
			s.tabIndex = on ? 0 : -1;
			s.classList.toggle('is-done', k < i);
		});
		frames.forEach((f, k) => {
			if (k === i + 1 || k === i) f.loading = 'eager';
			f.classList.toggle('is-on', k === i);
		});
		if (meta) meta.textContent = `Step ${i + 1} of ${steps.length} · ${lines[i].length} lines`;
		if (out) out.textContent = `1 page · ${steps[i].dataset.ms} ms`;
		if (caption) caption.textContent = steps[i].dataset.note || '';
		render(i, typed && !reduced);
	}

	function schedule() {
		clearTimeout(timer);
		if (!playing) return;
		section.style.setProperty('--step-ms', `${current === steps.length - 1 ? HOLD_MS : STEP_MS}ms`);
		section.classList.remove('is-ticking');
		void section.offsetWidth;
		section.classList.add('is-ticking');
		timer = window.setTimeout(
			() => {
				show((current + 1) % steps.length);
				schedule();
			},
			current === steps.length - 1 ? HOLD_MS : STEP_MS,
		);
	}

	function setPlaying(on: boolean) {
		playing = on;
		section.classList.toggle('is-playing', on);
		if (!on) section.classList.remove('is-ticking');
		play?.setAttribute('aria-pressed', String(on));
		if (playLabel) playLabel.textContent = on ? 'Pause' : 'Play';
		if (on) schedule();
		else clearTimeout(timer);
	}

	steps.forEach((s, i) => {
		s.addEventListener('click', () => {
			setPlaying(false);
			show(i);
		});
		s.addEventListener('keydown', (e) => {
			const step = e.key === 'ArrowRight' ? 1 : e.key === 'ArrowLeft' ? -1 : 0;
			if (!step) return;
			e.preventDefault();
			setPlaying(false);
			const n = (i + step + steps.length) % steps.length;
			show(n);
			steps[n].focus();
		});
	});
	play?.addEventListener('click', () => {
		if (!playing && current === steps.length - 1) show(0);
		setPlaying(!playing);
	});

	// The finished poster until the section is in view; then from the empty sheet, by itself.
	show(current, false);
	if (reduced) return;
	const io = new IntersectionObserver(
		([e]) => {
			if (e.isIntersecting && !seen) {
				seen = true;
				show(0);
				setPlaying(true);
			} else if (!e.isIntersecting && playing) {
				clearTimeout(timer);
				section.classList.remove('is-ticking');
			} else if (e.isIntersecting && playing) schedule();
		},
		{ threshold: 0.35 },
	);
	io.observe(section);
}
