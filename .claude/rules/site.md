---
paths:
  - "site/**"
---

# site/ — example.com

Astro, static output, TypeScript strict, plain CSS. Its own pnpm root (`pnpm@10.34.7`, Node ≥22.12). Deployed as the Worker `tidani-site` (custom domains `example.com`, `www.example.com`; www redirects to the apex in `worker/index.js`).

## Commands (from `site/`)

```bash
corepack pnpm install            # CI: --frozen-lockfile
pnpm dev
pnpm verify                      # build + check (astro check) + check:site; CI runs these
pnpm build && npx wrangler deploy   # manual; no CD
```

The `pre*` scripts run `scripts/tokens.mjs`, `assets.mjs` and `og.mjs`. The sitemap's `lastmod` needs full git history.

## Rules

- **CSP** (`public/_headers`):
  - Scripts are `'self'` and the Cloudflare beacon only; there are no inline scripts today. If you add one, `check:site` fails until its sha256 is added to `_headers`.
  - Styles are `'self'` only: no `style=""` and no `<style>` blocks.
- Colours come from `var(--ti-*)` or `color-mix()`, never hex.
- Animate only `transform` and `opacity`. Honour `prefers-reduced-motion`. Everything must be visible without JS.
- **Generated — don't edit:**
  - `src/styles/tokens.css` and `fonts.css` come from `../brand/tokens.json` (`node scripts/tokens.mjs --check`).
  - `public/` brand assets are copied in and gitignored.
  - The sitemap, `llms.txt`, `llms-full.txt` and `security.txt` are built from `src/lib/site-index.ts`.
- **Analytics:** `PUBLIC_CF_BEACON_TOKEN` is read at build time; unset means no script. The beacon records page views only.
- **Placeholders** to fill, not invent: `src/data/site.ts`, `plans.ts` (`[PRICE]`), `downloads.ts` (`[VERSION]`, `[SIZE]`, `[INSTALL COMMAND]`).
- **Legal pages** (`privacy`, `terms`) are reserved for other work. Don't edit them here.
- `robots.txt` allows everyone, AI agents included. There is no noindex, because staging and prod share hostnames.
- Design notes: `site/docs-design.md`.
