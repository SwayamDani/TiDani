---
paths:
  - "brand/**"
  - "client/packages/ui/**"
  - "client/packages/features/**"
  - "site/src/**"
---

# Brand: tokens, naming, user-facing copy

`brand/` is the design source of truth. Nothing else keeps its own copy of a colour, font or logo.

## Source and generated files

- Edit `brand/tokens.json` or `brand/src/build.mjs`, then run `npm run build` in `brand/`.
- Never hand-edit the generated `dist/`, `logos/`, `icons/`, `web/` or `illustrations/`. Every asset is listed in `manifest.json`.
- `npm run check` (CI) fails on contrast, stale generated files and assets missing from the manifest.
- Every text colour reaches 4.5:1 on bg, surface and raised, in light and dark.
- Code uses colour roles through `dist/tokens.css` / Tailwind token classes, never raw hex. Theme with `data-theme`.
- Fonts (Schibsted Grotesk, Fira Code) are self-hosted. Icons are Lucide. Don't redraw the logo.

## Naming and copy

- The product is **TiDani**, exactly. Domains (`example.com`) and internal `swarm` names stay lowercase.
- Users never see the words orchestrator, aligner, relay, Durable Object, embedding or chunk.
- Status is never colour alone: pair it with an icon or a word.
