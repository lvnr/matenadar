// @ts-check
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';

const GITHUB = 'https://github.com/lvnr/matenadar';

const EXAMPLES = fileURLToPath(new URL('./examples/', import.meta.url));
/** A font file's name as the site serves it: no brackets or commas in a URL (src/scripts/live.ts does the same). */
const safe = (/** @type {string} */ f) => f.replace(/[[\],]/g, (c) => (c === ']' ? '' : '-'));
const TYPES = { '.ttf': 'font/ttf', '.otf': 'font/otf', '.txt': 'text/plain; charset=utf-8', '.jpg': 'image/jpeg', '.jpeg': 'image/jpeg', '.png': 'image/png', '.svg': 'image/svg+xml' };

/**
 * What the front page needs to set its examples again in the browser: each
 * example's pictures (`examples/<id>/art/`) and the open licence faces with
 * their licences (`examples/fonts/`, fetched by its fetch.sh). Served at
 * /examples/… in development and copied into the build, so nothing is kept
 * twice in the repository.
 * @returns {import('astro').AstroIntegration}
 */
function exampleAssets() {
	/** @param {string} f */
	const wanted = (f) => /^fonts\/[^/]+\.(ttf|otf|txt)$/.test(f) || /^(?!og\/|_)[\w-]+\/art\/[^/]+\.(jpe?g|png|svg)$/i.test(f);
	const files = () =>
		fs
			.readdirSync(EXAMPLES, { withFileTypes: true })
			.filter((d) => d.isDirectory())
			.flatMap((d) => {
				const dir = d.name === 'fonts' ? 'fonts' : `${d.name}/art`;
				return fs.existsSync(path.join(EXAMPLES, dir)) ? fs.readdirSync(path.join(EXAMPLES, dir)).map((f) => `${dir}/${f}`) : [];
			})
			.filter(wanted);
	/** Where a file is served: fonts under their safe names. */
	const published = (/** @type {string} */ f) => (f.startsWith('fonts/') ? `fonts/${safe(f.slice(6))}` : f);
	return {
		name: 'example-assets',
		hooks: {
			'astro:server:setup': ({ server }) => {
				server.middlewares.use((req, res, next) => {
					const url = decodeURIComponent((req.url || '').split('?')[0]);
					const asked = url.startsWith('/examples/') ? url.slice('/examples/'.length) : '';
					const rel = files().find((f) => published(f) === asked) ?? '';
					const file = path.join(EXAMPLES, rel);
					if (!rel || !wanted(rel) || !file.startsWith(EXAMPLES) || !fs.existsSync(file)) return next();
					res.setHeader('Content-Type', TYPES[/** @type {keyof typeof TYPES} */ (path.extname(file).toLowerCase())] || 'application/octet-stream');
					fs.createReadStream(file).pipe(res);
				});
			},
			'astro:build:done': ({ dir }) => {
				const out = fileURLToPath(dir);
				for (const f of files()) {
					const to = path.join(out, 'examples', published(f));
					fs.mkdirSync(path.dirname(to), { recursive: true });
					fs.copyFileSync(path.join(EXAMPLES, f), to);
				}
			},
		},
	};
}

// The deployed origin, for canonical links and the sitemap. Override with
// SITE_URL when deploying elsewhere (SITE_URL=https://docs.example.com).
const site = process.env.SITE_URL || 'https://matenadar.levships.com';

export default defineConfig({
	site,
	output: 'static',
	build: { inlineStylesheets: 'auto' },
	// Keep font files as files (inlined as base64 they bloat every stylesheet);
	// anything else small, such as a short stylesheet, may still be inlined.
	vite: {
		build: {
			assetsInlineLimit: (file, content) => (/\.(woff2?|ttf|otf)$/.test(file) ? false : content.length < 4096),
		},
	},
	// Section roots without pages of their own go to their first page.
	redirects: {
		'/docs/getting-started': '/docs/getting-started/install/',
		'/docs/model': '/docs/model/overview/',
		'/docs/guides': '/docs/guides/operations/',
		'/docs/reference': '/docs/reference/cli/',
	},
	integrations: [
		exampleAssets(),
		starlight({
			title: 'matenadar',
			description:
				'A typesetting engine for anything that prints, for people and agents: a JSON model laid out with Typst to PDF, SVG, PNG and EPUB 3, in the terminal and in the browser.',
			favicon: '/favicon.svg',
			social: [
				{ icon: 'github', label: 'GitHub', href: GITHUB },
				{ icon: 'npm', label: 'npm', href: 'https://www.npmjs.com/package/@matenadar/wasm' },
			],
			editLink: { baseUrl: `${GITHUB}/edit/main/website/` },
			credits: false,
			// src/pages/404.astro renders the not-found page with StarlightPage.
			disable404Route: true,
			tableOfContents: { minHeadingLevel: 2, maxHeadingLevel: 3 },
			head: [
				{ tag: 'meta', attrs: { name: 'theme-color', content: '#ffffff', media: '(prefers-color-scheme: light)' } },
				{ tag: 'meta', attrs: { name: 'theme-color', content: '#09090b', media: '(prefers-color-scheme: dark)' } },
				{ tag: 'meta', attrs: { property: 'og:image', content: new URL('/og.jpg', site).href } },
				{ tag: 'meta', attrs: { property: 'og:image:width', content: '1200' } },
				{ tag: 'meta', attrs: { property: 'og:image:height', content: '630' } },
				{ tag: 'meta', attrs: { name: 'twitter:image', content: new URL('/og.jpg', site).href } },
			],
			customCss: [
				'@fontsource-variable/instrument-sans/standard.css',
				'@fontsource-variable/instrument-sans/standard-italic.css',
				'@fontsource/instrument-serif/400.css',
				'@fontsource/jetbrains-mono/400.css',
				'@fontsource/jetbrains-mono/500.css',
				'./src/styles/tokens.css',
				'./src/styles/starlight.css',
			],
			components: {
				SiteTitle: './src/components/starlight/SiteTitle.astro',
				Footer: './src/components/starlight/Footer.astro',
			},
			sidebar: [
				{
					label: 'Getting started',
					items: [
						{ label: 'Introduction', slug: 'docs' },
						{ label: 'Installing matenadar', slug: 'docs/getting-started/install' },
						{ label: 'Quick start', slug: 'docs/getting-started/quick-start' },
					],
				},
				{
					label: 'The document model',
					items: [
						{ label: 'Overview', slug: 'docs/model/overview' },
						{ label: 'The design', slug: 'docs/model/design' },
						{ label: 'Content', slug: 'docs/model/content' },
					],
				},
				{
					label: 'Guides',
					items: [
						{ label: 'Operations', slug: 'docs/guides/operations' },
						{ label: 'Preflight checks', slug: 'docs/guides/checks' },
						{ label: 'EPUB 3', slug: 'docs/guides/epub' },
						{ label: 'Working with agents', slug: 'docs/guides/agents' },
					],
				},
				{
					label: 'Reference',
					items: [
						{ label: 'Command line', slug: 'docs/reference/cli' },
						{ label: 'WebAssembly API', slug: 'docs/reference/wasm' },
						{ label: 'Rust crates', slug: 'docs/reference/rust' },
					],
				},
			],
		}),
	],
});
