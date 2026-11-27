/**
 * The examples (components/landing/Examples.astro). The shelf chooses one;
 * a line of JSON and the box it made point at each other, from either side;
 * Inspect shows the layout report; a deck's slides take turns; Edit live
 * loads the engine (live.ts) the first time it is asked for.
 *
 * Lines and boxes are looked up when they are pointed at, not kept, so the
 * live editor can set them again underneath (it says so with `ex:boxes`).
 */
import { animate, inView, stagger } from 'motion';
import type { Guides } from './guides';

const ease = [0.22, 1, 0.36, 1] as const;

interface Hit {
	id: string;
	r: number[];
}

/** The innermost box under a point of a sheet (fractions of its size). */
function boxesOf(sheet: HTMLElement): Hit[] {
	return [...sheet.querySelectorAll<HTMLElement>('.box')]
		.map((b) => ({ id: b.dataset.id || '', r: (b.dataset.r || '').split(',').map(Number) }))
		.filter((b) => b.r.length === 4)
		.sort((a, b) => (a.r[2] - a.r[0]) * (a.r[3] - a.r[1]) - (b.r[2] - b.r[0]) * (b.r[3] - b.r[1]));
}

/** Pointing, both ways, for one example. */
function link(item: HTMLElement, reduced: boolean) {
	const pre = item.querySelector<HTMLElement>('.code__pre');
	const cache = new WeakMap<HTMLElement, Hit[]>();
	let hot = '';
	const light = (id: string, scrollCode: boolean) => {
		if (id === hot) return;
		for (const el of item.querySelectorAll('.is-hot')) el.classList.remove('is-hot');
		hot = id;
		if (!id) return;
		const q = CSS.escape(id);
		for (const el of item.querySelectorAll(`.box[data-id="${q}"], .ln[data-id="${q}"]`)) el.classList.add('is-hot');
		const first = item.querySelector<HTMLElement>(`.ln[data-id="${q}"]`);
		const scroller = item.querySelector<HTMLElement>('.code__edit:not([hidden])') ?? pre;
		if (scrollCode && first && scroller) {
			const top = first.offsetTop - scroller.clientHeight / 3;
			const visible = first.offsetTop > scroller.scrollTop && first.offsetTop < scroller.scrollTop + scroller.clientHeight - 30;
			if (!visible) scroller.scrollTo({ top, behavior: reduced ? 'auto' : 'smooth' });
		}
	};
	item.addEventListener('pointerover', (e) => {
		const line = (e.target as HTMLElement).closest<HTMLElement>('.ln[data-id]');
		if (line) light(line.dataset.id || '', false);
	});
	item.addEventListener('pointerleave', () => light('', false));
	pre?.addEventListener('pointerleave', () => light('', false));
	// The live editor points too: at the line under the pointer, or the one being typed.
	item.addEventListener('ex:point', (e) => light((e as CustomEvent<{ id: string; scroll?: boolean }>).detail.id, !!(e as CustomEvent).detail.scroll));
	item.addEventListener('ex:boxes', () => {
		for (const s of item.querySelectorAll<HTMLElement>('.sheet')) cache.delete(s);
		hot = '';
	});
	// From the page to the JSON: the innermost box under the pointer lights its
	// lines and brings them into view.
	item.addEventListener('pointermove', (e) => {
		const sheet = (e.target as HTMLElement).closest<HTMLElement>('.sheet');
		if (!sheet) return;
		let boxes = cache.get(sheet);
		if (!boxes) cache.set(sheet, (boxes = boxesOf(sheet)));
		if (!boxes.length) return;
		const rect = sheet.getBoundingClientRect();
		const u = (e.clientX - rect.left) / rect.width;
		const v = (e.clientY - rect.top) / rect.height;
		const hit = boxes.find((b) => u >= b.r[0] && u <= b.r[2] && v >= b.r[1] && v <= b.r[3]);
		light(hit ? hit.id : '', true);
	});
	item.addEventListener('pointerout', (e) => {
		const from = (e.target as HTMLElement).closest('.sheet');
		if (from && !from.contains(e.relatedTarget as Node)) light('', false);
	});
	for (const sheet of item.querySelectorAll<HTMLElement>('.sheet')) if (sheet.querySelector('.box')) sheet.classList.add('is-pointable');

	// Inspect: the layout report's boxes over the page.
	const inspect = item.querySelector<HTMLButtonElement>('[data-inspect]');
	inspect?.addEventListener('click', () => {
		const on = !item.classList.contains('is-inspecting');
		item.classList.toggle('is-inspecting', on);
		inspect.setAttribute('aria-pressed', String(on));
	});
}

/** A deck's thumbnails choose the slide; the slides move on by themselves until touched. */
function deck(item: HTMLElement, reduced: boolean) {
	const thumbs = [...item.querySelectorAll<HTMLButtonElement>('.deck-nav__thumb')];
	if (!thumbs.length) return;
	const sheets = [...item.querySelectorAll<HTMLElement>('.sheet')];
	let current = 0;
	let auto = !reduced;
	const show = (i: number) => {
		current = i;
		sheets.forEach((s, k) => s.classList.toggle('sheet--active', k === i));
		thumbs.forEach((t, k) => t.setAttribute('aria-selected', String(k === i)));
		if (!reduced) animate(sheets[i], { opacity: [0.4, 1], transform: ['scale(0.985)', 'scale(1)'] }, { duration: 0.5, ease });
		item.dispatchEvent(new CustomEvent('ex:slide', { detail: i }));
	};
	thumbs.forEach((t, i) =>
		t.addEventListener('click', () => {
			auto = false;
			show(i);
		}),
	);
	inView(item, () => {
		const id = window.setInterval(() => auto && !item.hidden && show((current + 1) % sheets.length), 4200);
		return () => clearInterval(id);
	});
}

/** A page arriving the way a sheet comes off the press: the plates pass over it, then the paper settles. */
export function press(stage: HTMLElement, reduced: boolean) {
	const inner = stage.querySelector<HTMLElement>('.stage__inner');
	if (!inner) return;
	if (reduced) {
		inner.style.clipPath = 'none';
		return;
	}
	const sweep = animate(inner, { clipPath: ['inset(-60px 100% -60px -60px)', 'inset(-60px -60px -60px -60px)'] }, { duration: 1.1, ease });
	sweep.finished.then(() => (inner.style.clipPath = 'none'));
	const sheets = [...stage.querySelectorAll<HTMLElement>('.sheet')].filter((s) => getComputedStyle(s).display !== 'none');
	animate(sheets, { transform: ['translateY(22px)', 'translateY(0px)'] }, { duration: 1.2, delay: stagger(0.1), ease });
}

export function mountExamples(section: HTMLElement, { guides, reduced }: { guides: Guides; reduced: boolean }) {
	const picks = [...section.querySelectorAll<HTMLButtonElement>('[data-pick]')];
	const items = [...section.querySelectorAll<HTMLElement>('[data-ex]')];
	const word = section.querySelector<HTMLElement>('[data-giant]');
	let current = Math.max(0, picks.findIndex((p) => p.getAttribute('aria-selected') === 'true'));

	for (const item of items) {
		link(item, reduced);
		deck(item, reduced);
		const live = item.querySelector<HTMLButtonElement>('[data-live]');
		live?.addEventListener('click', () => {
			void import('./live').then((m) => m.toggle(item));
		});
	}

	function choose(i: number, focus = false) {
		if (i === current) return;
		current = i;
		const id = picks[i].dataset.pick;
		picks.forEach((p, k) => {
			const on = k === i;
			p.setAttribute('aria-selected', String(on));
			p.tabIndex = on ? 0 : -1;
		});
		if (focus) picks[i].focus();
		for (const item of items) item.hidden = item.dataset.ex !== id;
		const item = items.find((it) => it.dataset.ex === id);
		const next = picks[i].dataset.word || '';
		if (word) {
			if (reduced) word.textContent = next;
			else {
				// The old word wipes away to the right, the new one comes in from the left.
				animate(word, { clipPath: ['inset(0 0 0 0)', 'inset(0 0 0 100%)'] }, { duration: 0.28, ease: 'easeIn' }).finished.then(() => {
					word.textContent = next;
					guides.refresh(section);
					animate(word, { clipPath: ['inset(0 100% 0 0)', 'inset(0 0% 0 0)'] }, { duration: 0.9, ease }).finished.then(() => (word.style.clipPath = ''));
				});
			}
		}
		guides.refresh(section);
		if (!item) return;
		const stage = item.querySelector<HTMLElement>('.stage');
		if (stage) press(stage, reduced);
		if (!reduced) {
			animate(item.querySelectorAll('.ex__head > *'), { opacity: [0, 1], transform: ['translateY(10px)', 'translateY(0px)'] }, { duration: 0.6, delay: stagger(0.06), ease });
			animate(item.querySelector('.ex__code')!, { opacity: [0, 1] }, { duration: 0.45 });
		}
		item.dispatchEvent(new Event('ex:shown'));
	}

	picks.forEach((p, i) => {
		p.addEventListener('click', () => choose(i));
		p.addEventListener('keydown', (e) => {
			const step = e.key === 'ArrowRight' ? 1 : e.key === 'ArrowLeft' ? -1 : 0;
			if (e.key === 'Home') choose(0, true);
			else if (e.key === 'End') choose(picks.length - 1, true);
			else if (step) choose((i + step + picks.length) % picks.length, true);
			else return;
			e.preventDefault();
		});
	});
}
