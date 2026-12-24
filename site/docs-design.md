# Site design guide

The visual system the pages build on. Read this before adding a section. Rules: no hex colours
(derive from `--ti-*` with `color-mix()`), no `style=""` and no inline `<style>`/`<script>` (CSP;
`pnpm verify` fails), only animate `transform`/`opacity`, everything visible without JS, nothing
moves under `prefers-reduced-motion`.

## Files

| File | What |
| --- | --- |
| `src/styles/tokens.css` | generated from `brand/tokens.json` (`--ti-*`), do not edit |
| `src/styles/foundation.css` | derived tokens (`--fx-*`), dark scope, type, surfaces, backdrops, utilities |
| `src/styles/global.css` | layout and page components (header, buttons, hero, sections, footer) |
| `src/styles/journey.css` | the hero scene only |
| `public/scripts/flag.js` | sync, in `<head>`: adds `html.js` (removed again if site.js never starts) |
| `src/scripts/site.js` | menu, header, reveal, glow, magnetic, copy, pause-offscreen (all pages) |
| `src/scripts/journey.js` | hero scene controller (home only) |

JS on the home page: about 3.6 kB gzip in total (budget 20 kB). Add page scripts as
`<script>import "../scripts/x.js";</script>` in a component; Astro bundles them as external files
(`assetsInlineLimit: 0` in `astro.config.mjs` stops it inlining small ones).

## Tokens (`--fx-*`)

- Motion: `--fx-dur-1..5` (120, 200, 360, 600, 900 ms), `--fx-dur-ambient` (28 s),
  `--fx-ease` (brand), `--fx-ease-out` (expo, default for entrances), `--fx-ease-in-out`, `--fx-ease-spring`.
- Type: `--fx-fs-display / h1 / h2 / h3 / lead`, `--fx-track-display` (-0.045em), `--fx-track-tight`.
- Layout: `--fx-wrap` (1280px, `.wrap`), `--fx-header-h` (72px), `--fx-section-y` (section padding).
- Colour, per theme: `--fx-rose`, `--fx-tint`, `--fx-line-soft`, `--fx-line-strong`, `--fx-glass`,
  `--fx-glass-strong`, `--fx-glass-border`, `--fx-glass-hi` (top highlight), `--fx-glow`, `--fx-glow-soft`, `--fx-grad-text`.
- Elevation: `--fx-elev-1..4` (or classes `.elev-1..4`).

## Dark bands

`class="theme-dark"` on any element remaps `--ti-*` and `--fx-*` to the dark palette inside it,
in both page themes (the home hero, the "Private by design" band, the footer). Everything inside
just uses the normal tokens. The page itself follows `prefers-color-scheme`; design every light
section in both themes. A page that opens with a dark band: put `data-header-dark` on it and pass
`headerTone="dark"` to `Base` (the header is dark while over it).

## Classes

- Type: `.display`, `.h1`, `.h2`, `.h3`, `.lead`, `.mono`, `.grad-text` (accent to rose),
  `.kicker` / `.eyebrow` (mono label with a rule).
- Surfaces: `.surface`, `.glass` (blur with solid fallback), `.card`.
- Backdrops: parent `class="has-backdrop"`, first child `<Backdrop mesh grid dots grain fade soft />`.
- Buttons: `.btn`, `.btn.pri`, `.btn.ghost`, `.btn.sm`, `.btn.lg`; add `.shine` (sweep on hover) and
  `data-magnetic` (or `data-magnetic="0.3"` strength). Icon arrows: `<svg class="arr">` nudges on hover.
- Links: `.link-u` animated underline (single-line links).
- Entrance above the fold (CSS only): `.enter` plus `.enter-1..6` for delay.
- Pause CSS animations offscreen: `data-play` on the animated element (Backdrop and Marquee have it).

## Components (`src/components`)

- `<Reveal variant="up|fade|scale|left|right" delay={ms}>`: reveals once on scroll. Or put
  `class="reveal"` on elements directly. Stagger: `<Reveal as="ul" stagger={90}>` with
  `<li class="reveal">` children (site.js sets `--reveal-delay`).
- `<GlowCard as="a" href reveal>`: card with pointer-follow glow and hover lift.
- `<Pill tone="plain|accent|ok" mono dot live check>`.
- `<Marquee items={[...]} speed="slow|normal|fast" reverse label>` or children.
- `<CodeBlock code title prompt>`: copy button (hidden without JS; works under the CSP).
- `<Backdrop ... />`, `<HeroJourney />` (home hero scene; see the comment at its top).

## Adding an animation

1. Draw the final state in markup and CSS first; that is what no-JS and reduced-motion get.
2. Hide or offset only under `.js` or a JS-set class (e.g. `.is-anim`), never by default.
3. Animate `transform`/`opacity` with the `--fx-*` durations and easings.
4. Loops: add `data-play` so they pause offscreen; anything over 5 s that moves on its own needs
   a pause button (WCAG 2.2.2), like the hero.
5. Add a `prefers-reduced-motion: reduce` rule that removes the animation.
6. JS writes custom properties with `el.style.setProperty()` (allowed); never `style=""` or `setAttribute("style")`.
