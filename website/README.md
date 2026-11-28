# matenadar website

The front page (`/`), the documentation (`/docs/`) and the 3D desk
(`/fancy/`) at [matenadar.levships.com](https://matenadar.levships.com),
built with [Astro](https://astro.build) and
[Starlight](https://starlight.astro.build) as a static site for Cloudflare
Workers Static Assets.

```sh
npm install
npm run dev       # http://localhost:4321
npm run build     # → dist/
npm run preview
npm run deploy    # build, the 3D desk into dist/fancy/, then `wrangler deploy`
```

- **Node:** Astro 7 needs Node 22.23.4 or later (`.node-version` pins 26).
- **Site URL:** canonical links, the social card and the sitemap use
  `https://matenadar.levships.com`; set `SITE_URL` to build for another
  origin.
- **Examples:** every page the front page shows is the engine's own output.
  The documents are in `examples/` (one folder each, with its art; the open
  licence fonts and their licences come from `examples/fonts/fetch.sh`).
  `scripts/render-examples.py` builds them with `../target/release/matenadar`
  and writes the renders, PDFs and JSON to `public/examples/`, the poster set
  one step at a time (`examples/poster/steps.json`) to
  `public/examples/build/`, the layout reports, timings and fingerprints to
  `src/data/examples.json`, and the social card (`examples/og/doc.json`) to
  `public/og.jpg`. Run it after an example or the engine changes; the site
  itself never needs the engine. `scripts/jsonfmt.py` formats an example's
  JSON the way the page shows it.
- **Edit live:** the examples can be edited in the page. `src/scripts/live.ts`
  loads `@matenadar/wasm` from jsDelivr into a worker only when asked, with the
  example's faces and pictures, which `astro.config.mjs` serves from
  `examples/` (fonts under names without brackets) rather than keeping copies
  in `public/`. The book's pages are not editable: its faces are licensed.
- **The light:** `src/scripts/guides.ts` draws the construction lines and the
  pointer's light through them (and through the hero's screen, the big words
  and the dots of the wordmark at the foot); `src/scripts/light-hot.ts` adds
  its HDR core on screens that show more than paper white.
- **The mark:** `src/components/Mark.astro` draws the Մ with its editing
  handle, which can be pulled (it bends the arm and springs back) and held;
  `docs/brand/brand.py` typesets the README's banner and logo from the same
  geometry, and `public/favicon.svg` and `public/mark.svg` carry the small
  size's heavier handle.
- **Content:** the docs are in `src/content/docs/docs/`, distilled from
  `docs/model.md`, `crates/matenadar/src/{main,serve,lib}.rs` and
  `crates/matenadar-wasm/js/matenadar.d.ts`. Keep them in step with those files.
- **Theme:** `src/styles/tokens.css` holds the colours and faces shared by
  `src/styles/landing.css` (the front page) and `src/styles/starlight.css`
  (the docs); `ec.config.mjs` themes the code blocks with the same colours.
  Instrument Sans, Instrument Serif and JetBrains Mono are self-hosted
  through Fontsource. The front page's motion uses [Motion](https://motion.dev);
  its Մ is drawn on a canvas over the whole hero by `src/scripts/glyph.ts`
  (its handle pulls, a press drops ripples), and the closing's second line is
  printed in four colours by `src/scripts/halftone.ts`.
- **The 3D desk:** `scripts/fancy.sh` builds
  [matenadar-site](https://github.com/lvnr/matenadar-site) (a checkout at
  `FANCY_SRC`, by default `~/projects/matenadar-site`) with `--base /fancy/`
  into `dist/fancy/`. `npm run deploy` stops if the checkout is missing.
- **The old docs host:** `matenadar-docs.levships.com` redirects every path to
  the same path here: `redirect/` (`npm run deploy:redirect`).
- **Account:** when the Cloudflare login sees more than one account, set
  `CLOUDFLARE_ACCOUNT_ID` to the one that holds `levships.com` for both
  deploys.
- **Cache:** `prebuild` clears Astro's content cache, which otherwise keeps
  rendered pages pointing at an earlier code-block stylesheet after
  `ec.config.mjs` changes. `public/_headers` sets the caching.
- The WebAssembly module is not served from here (it is larger than
  Cloudflare's 25 MiB file limit); the docs point at jsDelivr.
