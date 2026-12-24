// Builds every TiDani brand output from tokens.json and the drawings below.
// `node src/build.mjs` writes them; `--check` writes nothing and fails on a contrast miss, a
// stale output, or a file the manifest doesn't list.

import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { Resvg } from "@resvg/resvg-js";
import opentype from "opentype.js";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");
const CHECK = process.argv.includes("--check");
const tokens = JSON.parse(readFileSync(join(ROOT, "tokens.json"), "utf8"));
const { plum, marigold, ink, white } = tokens.brand;
const { light, dark } = tokens.color;

const font = (() => {
  const file = readFileSync(join(ROOT, "fonts/SchibstedGrotesk-Bold.ttf"));
  return opentype.parse(file.buffer.slice(file.byteOffset, file.byteOffset + file.byteLength));
})();

const outputs = new Map();
const put = (path, content, use) => outputs.set(path, { content: Buffer.from(content), use });

// ── Contrast ─────────────────────────────────────────────────────────

const channel = (v) => (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4);
function luminance(hex) {
  const [r, g, b] = [1, 3, 5].map((i) => channel(parseInt(hex.slice(i, i + 2), 16) / 255));
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}
function contrast(a, b) {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

const failures = [];
for (const [mode, c] of Object.entries(tokens.color)) {
  for (const ground of ["bg", "surface", "raised"]) {
    for (const text of ["fg", "muted", "accent", "second", "ok", "warn", "err"]) {
      const ratio = contrast(c[text], c[ground]);
      if (ratio < 4.5) failures.push(`${mode}: ${text} on ${ground} is ${ratio.toFixed(2)}, needs 4.5`);
    }
  }
  const ratio = contrast(c["on-accent"], c.accent);
  if (ratio < 4.5) failures.push(`${mode}: on-accent on accent is ${ratio.toFixed(2)}, needs 4.5`);
}

// ── Code outputs ─────────────────────────────────────────────────────

const vars = (group, prefix) => Object.entries(group).map(([k, v]) => `  --ti-${prefix}${k}: ${v};`).join("\n");
const textVars = Object.entries(tokens.text).map(([k, [size, height]]) => `  --ti-text-${k}: ${size};\n  --ti-text-${k}-height: ${height};`).join("\n");

put("dist/tokens.css", `/* Generated from brand/tokens.json. Edit that file, then run npm run build. */
:root {
${vars(light, "")}
  --ti-plum: ${plum};
  --ti-marigold: ${marigold};
${vars(tokens.font, "font-")}
${textVars}
${vars(tokens.space, "space-")}
${vars(tokens.radius, "radius-")}
${vars(tokens.shadow, "shadow-")}
${vars(tokens.motion, "motion-")}
  color-scheme: light;
}
@media (prefers-color-scheme: dark) {
  :root:not([data-theme="light"]) {
${vars(dark, "").replaceAll("  --", "    --")}
    color-scheme: dark;
  }
}
:root[data-theme="dark"] {
${vars(dark, "")}
  color-scheme: dark;
}
@media (prefers-reduced-motion: reduce) {
  :root {
    --ti-motion-fast: 0ms;
    --ti-motion-base: 0ms;
    --ti-motion-slow: 0ms;
  }
}
`, "CSS variables for client/ and site/");

const themeLines = [
  ...Object.keys(light).map((k) => `  --color-${k}: var(--ti-${k});`),
  "  --font-sans: var(--ti-font-sans);",
  "  --font-mono: var(--ti-font-mono);",
  ...Object.keys(tokens.text).flatMap((k) => [`  --text-${k}: var(--ti-text-${k});`, `  --text-${k}--line-height: var(--ti-text-${k}-height);`]),
  ...Object.keys(tokens.radius).map((k) => `  --radius-${k}: var(--ti-radius-${k});`),
  // One unit for Tailwind's whole numeric scale (p-3, h-11, ...). Naming the steps --spacing-1..8
  // would make 1-8 the brand steps and every other number 4px multiples, so h-7 would be 48px
  // beside w-12 at 48px. The steps stay as --ti-space-* for CSS outside Tailwind.
  "  --spacing: var(--ti-space-1);",
  ...Object.keys(tokens.shadow).map((k) => `  --shadow-${k}: var(--ti-shadow-${k});`),
];
put("dist/tailwind-theme.css", `/* Generated from brand/tokens.json. Import after tokens.css. */
@theme inline {
${themeLines.join("\n")}
}
`, "Tailwind v4 theme for client/ and site/");

put("dist/fonts.css", `/* Self-hosted, so no customer's browser calls a font service. */
@font-face {
  font-family: "Schibsted Grotesk";
  src: url("../fonts/SchibstedGrotesk-Variable.woff2") format("woff2");
  font-weight: 400 900;
  font-display: swap;
}
@font-face {
  font-family: "Fira Code";
  src: url("../fonts/FiraCode-Variable.woff2") format("woff2");
  font-weight: 300 700;
  font-display: swap;
}
`, "Font faces for client/ and site/");

// ── Drawings ─────────────────────────────────────────────────────────

/** The mark on a 48 grid. Small sizes use heavier nodes and lines so they survive at 16 px. */
function mark(color, { small = false } = {}) {
  const [x1, x2, top, bottom, r, width] = small ? [9, 39, 11, 39, 7.5, 6.5] : [10, 38, 12, 38, 6, 4.5];
  return `<g><path d="M${x1} ${top}H${x2}M24 ${top}V${bottom}" fill="none" stroke="${color}" stroke-width="${width}" stroke-linecap="round"/>`
    + `<circle cx="${x1}" cy="${top}" r="${r}" fill="${color}"/><circle cx="${x2}" cy="${top}" r="${r}" fill="${color}"/><circle cx="24" cy="${bottom}" r="${r}" fill="${color}"/></g>`;
}

const svg = (w, h, body, extra = "") =>
  `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}"${extra}>${body}</svg>\n`;

function text(value, x, baseline, size, color) {
  const path = font.getPath(value, x, baseline, size);
  return { body: `<path d="${path.toPathData(2)}" fill="${color}"/>`, width: font.getAdvanceWidth(value, size) };
}

function lockup(markColor, wordColor) {
  const size = 44;
  const word = text("TiDani", 62, 40, size, wordColor);
  const w = Math.ceil(62 + word.width);
  return svg(w, 48, mark(markColor) + word.body);
}

const scaled = (body, scale, x, y) => `<g transform="translate(${x} ${y}) scale(${scale})">${body}</g>`;

/** Full-bleed tile, for Windows, Linux and favicons. */
function tile(size, { small = false, rx = 0.22 } = {}) {
  const k = size / 48;
  return svg(size, size, `<rect width="${size}" height="${size}" rx="${size * rx}" fill="${plum}"/>`
    + scaled(mark(marigold, { small }), k * 0.68, size * 0.16, size * 0.16));
}

/** The macOS shape: 824 of 1024, with the empty margin Apple's icon grid expects. */
function macTile() {
  return svg(1024, 1024, `<rect x="100" y="100" width="824" height="824" rx="185" fill="${plum}"/>`
    + scaled(mark(marigold), 824 / 48 * 0.68, 100 + 824 * 0.16, 100 + 824 * 0.16));
}

/** Android and PWA masking can crop to a circle: the mark stays inside the middle 60%. */
function maskable(size) {
  const k = size / 48;
  return svg(size, size, `<rect width="${size}" height="${size}" fill="${plum}"/>` + scaled(mark(marigold), k * 0.5, size * 0.25, size * 0.25));
}

function png(source, width) {
  return Buffer.from(new Resvg(source, { fitTo: { mode: "width", value: width } }).render().asPng());
}

/** A .ico holding PNG frames, largest last. */
function ico(frames) {
  const head = Buffer.alloc(6 + frames.length * 16);
  head.writeUInt16LE(1, 2);
  head.writeUInt16LE(frames.length, 4);
  let offset = head.length;
  frames.forEach(({ size, data }, i) => {
    const at = 6 + i * 16;
    head.writeUInt8(size >= 256 ? 0 : size, at);
    head.writeUInt8(size >= 256 ? 0 : size, at + 1);
    head.writeUInt16LE(1, at + 4);
    head.writeUInt16LE(32, at + 6);
    head.writeUInt32LE(data.length, at + 8);
    head.writeUInt32LE(offset, at + 12);
    offset += data.length;
  });
  return Buffer.concat([head, ...frames.map((f) => f.data)]);
}

/** A .icns holding PNG entries. */
function icns(entries) {
  const parts = entries.map(([type, data]) => {
    const head = Buffer.alloc(8);
    head.write(type, 0, "ascii");
    head.writeUInt32BE(data.length + 8, 4);
    return Buffer.concat([head, data]);
  });
  const file = Buffer.concat(parts);
  const head = Buffer.alloc(8);
  head.write("icns", 0, "ascii");
  head.writeUInt32BE(file.length + 8, 4);
  return Buffer.concat([head, file]);
}

// ── Logos ────────────────────────────────────────────────────────────

const markFile = (color, small) => svg(48, 48, mark(color, { small }));
put("logos/mark-plum.svg", markFile(plum), "Mark on light backgrounds");
put("logos/mark-marigold.svg", markFile(marigold), "Mark on dark backgrounds");
put("logos/mark-white.svg", markFile(white), "One-colour mark on plum or photos");
put("logos/mark-ink.svg", markFile(ink), "One-colour mark for print and stamps");
put("logos/mark-small-plum.svg", markFile(plum, true), "Mark under 32 px, light backgrounds");
put("logos/mark-small-marigold.svg", markFile(marigold, true), "Mark under 32 px, dark backgrounds");
put("logos/logo-light.svg", lockup(plum, light.fg), "Logo on light backgrounds");
put("logos/logo-dark.svg", lockup(marigold, dark.fg), "Logo on dark backgrounds");
put("logos/logo-white.svg", lockup(white, white), "One-colour logo on plum or photos");
put("logos/logo-ink.svg", lockup(ink, ink), "One-colour logo for print");
put("logos/logo-light.png", png(lockup(plum, light.fg), 640), "Logo where SVG isn't accepted, light");
put("logos/logo-dark.png", png(lockup(marigold, dark.fg), 640), "Logo where SVG isn't accepted, dark");

// ── App icons ────────────────────────────────────────────────────────

const iconAt = (size) => png(tile(1024, { small: size <= 32 }), size);
for (const size of [16, 24, 32, 48, 64, 128, 256, 512, 1024]) {
  put(`icons/linux/${size}x${size}.png`, iconAt(size), "Linux app icon");
}
put("icons/windows/icon.ico", ico([16, 24, 32, 48, 64, 256].map((size) => ({ size, data: iconAt(size) }))), "Windows app and installer icon");
const macAt = (size) => png(macTile(), size);
put("icons/macos/icon.icns", icns([
  ["icp4", macAt(16)], ["icp5", macAt(32)], ["icp6", macAt(64)], ["ic07", macAt(128)],
  ["ic08", macAt(256)], ["ic09", macAt(512)], ["ic10", macAt(1024)],
]), "macOS app icon, for when macOS ships");
put("icons/source/app-icon.svg", tile(1024), "App icon master");

// Tray icons are single-colour: the desktop panel supplies the contrast.
for (const size of [16, 22, 24, 32, 48]) {
  put(`icons/tray/ink-${size}.png`, png(markFile(ink, true), size), "Tray icon on light panels");
  put(`icons/tray/white-${size}.png`, png(markFile(white, true), size), "Tray icon on dark panels");
}
put("icons/tray/trayTemplate.png", png(markFile("#000000", true), 16), "macOS menu bar icon");
put("icons/tray/trayTemplate@2x.png", png(markFile("#000000", true), 32), "macOS menu bar icon, retina");

// ── Web ──────────────────────────────────────────────────────────────

put("web/favicon.svg", `<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48"><style>g{color:${plum}}@media (prefers-color-scheme:dark){g{color:${marigold}}}</style>${mark("currentColor", { small: true })}</svg>\n`, "Browser tab icon");
put("web/favicon.ico", ico([16, 32, 48].map((size) => ({ size, data: iconAt(size) }))), "Fallback tab icon");
put("web/apple-touch-icon.png", png(tile(1024, { rx: 0 }), 180), "iOS home screen");
put("web/icon-192.png", png(tile(1024), 192), "PWA icon");
put("web/icon-512.png", png(tile(1024), 512), "PWA icon");
put("web/icon-maskable-512.png", png(maskable(1024), 512), "PWA icon for masked launchers");

function socialImage() {
  const backdrop = scaled(mark("#6d2b66"), 15, 660, -40);
  const logo = scaled(mark(marigold), 2.5, 96, 196);
  const word = text("TiDani", 240, 300, 128, white);
  const line = text("Answers from your company's own files.", 100, 430, 46, white);
  return svg(1200, 630, `<rect width="1200" height="630" fill="${plum}"/>` + backdrop + logo + word.body + line.body);
}
put("web/social-1200x630.png", png(socialImage(), 1200), "Link previews");

// ── State illustrations ──────────────────────────────────────────────

/** One style for every empty and error state: the mark's nodes and lines, on a 320 by 200 canvas. */
const scenes = {
  "no-nodes": (c) => `<path d="M95 62H225M160 62V146" stroke="${c.line}" stroke-width="7" stroke-linecap="round" stroke-dasharray="1 15"/>`
    + `<circle cx="95" cy="62" r="20" fill="${c.raised}" stroke="${c.line}" stroke-width="3" stroke-dasharray="6 7"/>`
    + `<circle cx="225" cy="62" r="20" fill="${c.raised}" stroke="${c.line}" stroke-width="3" stroke-dasharray="6 7"/>`
    + `<circle cx="160" cy="146" r="20" fill="${c.accent}"/><path d="M160 136V156M150 146H170" stroke="${c.ground}" stroke-width="5" stroke-linecap="round"/>`,
  "no-files": (c) => `<path d="M112 30H186L216 60V170H112Z" fill="${c.raised}" stroke="${c.line}" stroke-width="4" stroke-linejoin="round"/>`
    + `<path d="M186 30V60H216" fill="none" stroke="${c.line}" stroke-width="4" stroke-linejoin="round"/>`
    + `<path d="M134 88H194M134 112H194M134 136H168" stroke="${c.line}" stroke-width="7" stroke-linecap="round"/>`
    + `<circle cx="222" cy="150" r="20" fill="${c.accent}"/><path d="M222 140V160M212 150H232" stroke="${c.ground}" stroke-width="5" stroke-linecap="round"/>`,
  "no-chats": (c) => `<path d="M84 44H236Q252 44 252 60V122Q252 138 236 138H136L100 168V138H84Q68 138 68 122V60Q68 44 84 44Z" fill="${c.raised}" stroke="${c.line}" stroke-width="4" stroke-linejoin="round"/>`
    + `<path d="M124 91H196" stroke="${c.line}" stroke-width="5" stroke-linecap="round"/>`
    + `<circle cx="124" cy="91" r="12" fill="${c.accent}"/><circle cx="160" cy="91" r="12" fill="${c.accent}"/><circle cx="196" cy="91" r="12" fill="${c.accent}"/>`,
  offline: (c) => `<path d="M95 62H225" stroke="${c.accent}" stroke-width="7" stroke-linecap="round"/>`
    + `<path d="M160 62V146" stroke="${c.line}" stroke-width="7" stroke-linecap="round" stroke-dasharray="1 15"/>`
    + `<circle cx="95" cy="62" r="20" fill="${c.accent}"/><circle cx="225" cy="62" r="20" fill="${c.accent}"/>`
    + `<circle cx="160" cy="146" r="20" fill="${c.raised}" stroke="${c.warn}" stroke-width="4" stroke-dasharray="6 7"/>`,
  "not-found": (c) => `<path d="M70 150L128 86M128 86L176 112M242 58L212 92" stroke="${c.line}" stroke-width="7" stroke-linecap="round"/>`
    + `<path d="M176 112L212 92" stroke="${c.line}" stroke-width="7" stroke-linecap="round" stroke-dasharray="1 15"/>`
    + `<circle cx="70" cy="150" r="17" fill="${c.accent}"/><circle cx="128" cy="86" r="17" fill="${c.accent}"/><circle cx="176" cy="112" r="17" fill="${c.accent}"/>`
    + `<circle cx="242" cy="58" r="17" fill="${c.raised}" stroke="${c.line}" stroke-width="3" stroke-dasharray="6 7"/>`,
};
const USES = { "no-nodes": "Workspace with no nodes", "no-files": "Knowledge with no files", "no-chats": "Ask with no conversations", offline: "Connection lost", "not-found": "Page not found" };
for (const [name, draw] of Object.entries(scenes)) {
  for (const [mode, c] of Object.entries(tokens.color)) {
    put(`illustrations/${name}-${mode}.svg`, svg(320, 200, draw({ ...c, ground: c.surface })), USES[name]);
  }
}

// ── Manifest ─────────────────────────────────────────────────────────

const PLANNED = [
  ["Hero image", "Landing page", "Phase 8"],
  ["Feature images", "Landing page", "Phase 8"],
  ["Product screenshots", "Landing page and docs", "Phase 9, from the real screens"],
  ["Mesh background", "Landing page", "Phase 8"],
  ["Windows installer graphics", "Installer", "Phase 9"],
  ["macOS DMG background", "Installer", "When macOS ships"],
  ["Docs images", "Docs", "Phase 8"],
  ["Pricing visuals", "Pricing page", "Phase 8"],
  ["Email header", "Customer emails", "Phase 3"],
  ["Store graphics", "App stores", "When mobile ships"],
].map(([name, use, due]) => ({ name, use, due }));

const FONTS = {
  "fonts/SchibstedGrotesk-Variable.woff2": "UI and display type (SIL OFL)",
  "fonts/SchibstedGrotesk-Bold.ttf": "Source for the outlined wordmark",
  "fonts/SchibstedGrotesk-OFL.txt": "Font licence",
  "fonts/FiraCode-Variable.woff2": "Code and file names (SIL OFL)",
  "fonts/FiraCode-OFL.txt": "Font licence",
};

function pngSize(data) {
  return `${data.readUInt32BE(16)}x${data.readUInt32BE(20)}`;
}
const assets = [...outputs].map(([path, { content, use }]) => ({
  path,
  format: path.split(".").pop(),
  ...(path.endsWith(".png") ? { size: pngSize(content) } : {}),
  use,
}));
const fontEntries = Object.entries(FONTS).map(([path, use]) => ({ path, format: path.split(".").pop(), use }));
const manifest = { generatedBy: "brand/src/build.mjs", assets: [...assets, ...fontEntries].sort((a, b) => a.path.localeCompare(b.path)), planned: PLANNED };
put("manifest.json", `${JSON.stringify(manifest, null, 2)}\n`, "Asset inventory");

// ── Write or check ───────────────────────────────────────────────────

const tracked = ["logos", "icons", "web", "illustrations", "dist"];
function listed(dir) {
  const at = join(ROOT, dir);
  if (!existsSync(at)) return [];
  return readdirSync(at).flatMap((name) => {
    const full = join(at, name);
    return statSync(full).isDirectory() ? listed(relative(ROOT, full)) : [relative(ROOT, full)];
  });
}

if (CHECK) {
  for (const [path, { content }] of outputs) {
    const full = join(ROOT, path);
    if (!existsSync(full)) failures.push(`${path} is missing: run npm run build`);
    else if (!readFileSync(full).equals(content)) failures.push(`${path} is stale: run npm run build`);
  }
  for (const path of tracked.flatMap(listed)) {
    if (!outputs.has(path)) failures.push(`${path} isn't in the manifest`);
  }
  for (const path of Object.keys(FONTS)) {
    if (!existsSync(join(ROOT, path))) failures.push(`${path} is missing`);
  }
} else {
  for (const dir of tracked) rmSync(join(ROOT, dir), { recursive: true, force: true });
  for (const [path, { content }] of outputs) {
    mkdirSync(dirname(join(ROOT, path)), { recursive: true });
    writeFileSync(join(ROOT, path), content);
  }
}

if (failures.length > 0) {
  console.error(failures.join("\n"));
  process.exit(1);
}
console.log(`${CHECK ? "Checked" : "Built"} ${outputs.size} files; contrast passes in both modes.`);
