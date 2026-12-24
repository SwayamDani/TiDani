# TiDani public site

Astro 7 (static output, TypeScript strict), plain CSS on the brand tokens. Own pnpm root, separate from `client/` and `cloud/`.

```
corepack pnpm install
corepack pnpm dev        # http://localhost:4321
corepack pnpm build      # writes dist/ (format: file, so /pricing is pricing.html)
corepack pnpm check      # astro check
corepack pnpm preview
```

`predev`/`prebuild` run `scripts/tokens.mjs` (writes `src/styles/tokens.css` and `fonts.css` from `../brand/tokens.json`; committed, like `brand/dist`; `node scripts/tokens.mjs --check` verifies) and `scripts/assets.mjs` (copies fonts, favicons, social image, logos and 404 art from `../brand` into git-ignored `public/`).

## Env

- `PUBLIC_CF_BEACON_TOKEN`: Cloudflare Web Analytics token. When set at build time, `Base.astro` adds the beacon script (page views only; the site has no prompts or answers). Unset means no script. See `.env.example`.

## Where things live

- Placeholders and config: `src/data/site.ts` (name, URLs, emails, legal name, nav, footer), `src/data/plans.ts` (plans, features, comparison, `[PRICE]` etc.), `src/data/downloads.ts` (per-OS URL, `[VERSION]`, `[SIZE]`, `[INSTALL COMMAND]`). `astro.config.mjs` repeats the site URL.
- `src/layouts/Base.astro`: props `title, description, path, ogImage?, noindex?, jsonLd?` plus a named `head` slot. One canonical, Open Graph and Twitter tags.
- `src/styles/foundation.css` (visual system: `--fx-*` tokens, `.theme-dark`, backdrops, reveal/glow/magnetic utilities), `global.css` (layout and components), `journey.css` (hero scene). Colours only via `var(--ti-*)`/`color-mix()`. See `docs-design.md`.
- Scripts: `public/scripts/flag.js` (sync `html.js` flag), `src/scripts/site.js`, `src/scripts/journey.js`; bundled as external files.
- Reserved for other work: `src/content/docs/`, `src/pages/privacy.astro`, `privacy-policy.astro`, `terms.astro`, `public/` robots/sitemap, `scripts/` checks.

## Machine-readable files, checks and deploy

- Generated at build from `src/lib/site-index.ts`: `sitemap.xml` (static pages with `lastmod` from `git log`, docs with their `updated`; no 404), `llms.txt`, `llms-full.txt` (docs bodies), `.well-known/security.txt` (Expires about a year ahead, refreshed every deploy). Hand-written: `public/robots.txt` (allows everything, AI agents included; no noindex because staging and production share hostnames) and `public/_headers`.
- `_headers` CSP: scripts are `'self'`, the Cloudflare insights beacon, and the pages' inline scripts pinned by sha256 hash. If you change or add an inline script, `pnpm check:site` fails until its hash is added. Styles are `'self'` only: no `style=""` attributes or `<style>` blocks (JS may still use `element.style.setProperty`).
- `pnpm check:site` (after a build) checks sitemap vs built files, robots, security.txt, one canonical/title/description/og:image per page, llms links, script sources and inline hashes, and internal links. `pnpm verify` runs build, check, check:site.
- Deploy: `wrangler.jsonc` is a static-assets Worker `tidani-site` serving `dist/`, with `dist/404.html` answered with status 404. No routes: it runs at its workers.dev preview URL (`npx wrangler deploy` after a build); the example.com hostname is attached by hand.
