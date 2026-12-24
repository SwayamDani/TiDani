# TiDani brand

The source of truth for how TiDani looks and sounds. The website, web app and desktop app all
build from this folder, and nothing keeps its own copy of a colour, font or logo.

```bash
npm ci           # once
npm run build    # regenerate everything from tokens.json and src/build.mjs
npm run check    # what CI runs: contrast, stale files, files missing from the manifest
```

Don't edit anything in `dist/`, `logos/`, `icons/`, `web/` or `illustrations/` by hand. Change
`tokens.json` or `src/build.mjs` and rebuild.

## Identity

- **Name:** TiDani, always with a capital T and a capital D. Never Tidani, TIDANI or tidani.
- **Domains and internal names stay lowercase or unchanged:** `example.com`, and internal `swarm`
  names, which users don't see.
- **What it is:** TiDani answers questions from a company's own files, with sources, across the
  computers that hold them.
- **Personality:** friendly, confident, distinctive. Warm with people, exact about facts.
- **Avoid:** hype, jokes in error messages, security theatre, and robot or sci-fi imagery.
- **Draft tagline:** "Answers from your company's own files."

## Logo

The mark is three connected nodes forming a T: a company's computers joined as one.

| File | Use |
|---|---|
| `logos/logo-light.svg` | Logo on light backgrounds |
| `logos/logo-dark.svg` | Logo on dark backgrounds |
| `logos/logo-white.svg`, `logos/logo-ink.svg` | One-colour use |
| `logos/mark-*.svg` | The mark alone, 32 px and above |
| `logos/mark-small-*.svg` | The mark under 32 px, with heavier nodes and lines |

- Plum leads in light mode and marigold leads in dark mode.
- Keep clear space of at least one node's width around the logo.
- Minimum sizes: logo 80 px wide, mark 16 px using the small version.
- Don't redraw, recolour, stretch, rotate, outline or add effects to it.
- Don't set the wordmark in live text. Use the logo files.
- The app icon is a marigold mark on a plum tile on every platform.

## Colour

Code uses these roles through `dist/tokens.css` or the Tailwind theme, never raw hex values.

| Role | Light | Dark | Use |
|---|---|---|---|
| `bg` | `#faf6fa` | `#1a0f1e` | Page |
| `surface` | `#ffffff` | `#241529` | Cards and panels |
| `raised` | `#f1e6f0` | `#311e37` | Sidebars, hover, selected |
| `fg` | `#25122a` | `#f6edf6` | Main text |
| `muted` | `#654f69` | `#bda9c0` | Secondary text |
| `line` | `#e6d6e6` | `#402a47` | Borders |
| `accent` | `#5b1f55` | `#f2b83a` | Main actions, links, the mark |
| `on-accent` | `#ffffff` | `#1a0f1e` | Text on accent |
| `second` | `#8a5a00` | `#e6a8dc` | Small highlights, used sparingly |
| `ok` | `#1a6e45` | `#7fdcae` | Online, success |
| `warn` | `#9a4a00` | `#ff9f5a` | Needs attention |
| `err` | `#a8222e` | `#ff9c94` | Failed |

Status always pairs colour with an icon or a word. All text colours reach 4.5:1 on `bg`, `surface`
and `raised` in both modes, and `npm run check` fails if a change breaks that.

## Type

- **Schibsted Grotesk:** all UI, headings and reading text.
- **Fira Code:** code, file names, citations and node names.

Fonts are self-hosted from `fonts/`, so no customer's browser calls a font service. Both use the
SIL Open Font License.

The scale runs `xs` 12, `sm` 14, `base` 16, `lg` 18, `xl` 22, `2xl` 28, `3xl` 36 and `4xl` 48 px.
Answers use `base`. Keep reading text under about 70 characters wide.

## Layout and motion

- **Spacing:** the 8-step `space` scale, from 4 to 64 px.
- **Radius:** `sm` for inputs, `md` for buttons, `lg` for cards, `xl` for windows, `full` for pills.
- **Shadow:** only for things floating above the page, such as menus and dialogs.
- **Motion:** quick and purposeful: 120 ms for hover, 200 ms for most changes, 320 ms for panels.
  The tokens drop to zero when someone asks for reduced motion.
- **Streaming answers:** text appears without bouncing or fading, so it stays easy to read.

## Icons and illustration

- **Icons:** Lucide, at 1.75 px stroke with rounded ends.
- **Illustrations:** nodes, lines and simple document shapes on a 320 by 200 canvas. Dashed outlines
  mean missing or offline. Each comes in a light and a dark version in `illustrations/`.
- **No** mascots, 3D renders, stock photos or gradients.

## Voice

Write the way a helpful colleague talks: plain, warm and specific.

| Instead of | Write |
|---|---|
| Error 503: node unavailable | finance-laptop has stepped away. Ask again once it's back. |
| Operation completed successfully | Saved |
| Are you sure? | Remove finance-laptop from this workspace? |
| Ingestion pipeline running | Reading your files |

- **Words users see:** computer or node, workspace, knowledge, files, sources, people, teams.
- **Words users never see:** orchestrator, aligner, relay, Durable Object, embedding, chunk.
- Use sentence case. Buttons say what they do. Errors say what happened and what to do next.

## Using it in code

```css
@import "../../brand/dist/fonts.css";
@import "../../brand/dist/tokens.css";
@import "../../brand/dist/tailwind-theme.css";
```

Theme with `data-theme="light"` or `data-theme="dark"` on the root element. With neither, it follows
the system setting.

## Inventory

`manifest.json` lists every asset, with its size, format and use, and `planned` lists what's still
to come with the phase it's due. Done now: logos, app icons, tray icons, web icons, the social image
and state illustrations.
