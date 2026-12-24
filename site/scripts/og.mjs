// Renders public/og-1200x630.png (the default Open Graph image) from an SVG with @resvg/resvg-js.
// Reproducible: same inputs, same PNG. resvg is read from site/node_modules, else brand/node_modules;
// if neither exists the brand social image is copied so the build never breaks.
import { copyFileSync, existsSync, mkdirSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");
const BRAND = join(ROOT, "../brand");
const OUT = join(ROOT, "public/og-1200x630.png");
mkdirSync(dirname(OUT), { recursive: true });

let Resvg;
for (const base of [ROOT, BRAND]) {
  try { ({ Resvg } = createRequire(join(base, "package.json"))("@resvg/resvg-js")); break; } catch { /* try next */ }
}
if (!Resvg) {
  console.warn("og: @resvg/resvg-js not found, copying the brand social image instead");
  copyFileSync(join(BRAND, "web/social-1200x630.png"), OUT);
  process.exit(0);
}

const BG = "#1a0f1e", GOLD = "#f2b83a", FG = "#f6edf6", MUTED = "#bda9c0", PLUM = "#5b1f55", ROSE = "#e6a8dc";
const hub = { x: 905, y: 318 };
const nodes = [
  { x: 760, y: 130, on: true }, { x: 1075, y: 150, on: true }, { x: 1110, y: 345, on: true },
  { x: 1000, y: 510, on: false }, { x: 735, y: 470, on: true }, { x: 640, y: 300, on: true },
];
const grid = [];
for (let x = 0; x <= 1200; x += 60) grid.push(`<path d="M${x} 0V630"/>`);
for (let y = 0; y <= 630; y += 60) grid.push(`<path d="M0 ${y}H1200"/>`);
const links = nodes.map((n) => n.on
  ? `<path d="M${hub.x} ${hub.y}L${n.x} ${n.y}" stroke="${GOLD}" stroke-opacity=".55" stroke-width="2.5"/>`
  : `<path d="M${hub.x} ${hub.y}L${n.x} ${n.y}" stroke="${ROSE}" stroke-opacity=".35" stroke-width="2" stroke-dasharray="3 9" stroke-linecap="round"/>`).join("");
const pc = (n) => {
  const a = n.on ? 1 : 0.5;
  return `<g transform="translate(${n.x - 42} ${n.y - 32})" opacity="${a}">
    <rect width="84" height="56" rx="9" fill="#241529" stroke="${n.on ? GOLD : ROSE}" stroke-opacity="${n.on ? 0.8 : 0.4}" stroke-width="2"/>
    <rect x="12" y="14" width="22" height="16" rx="3" fill="${ROSE}" fill-opacity=".55"/>
    <rect x="42" y="16" width="30" height="4" rx="2" fill="${GOLD}" fill-opacity="${n.on ? 0.9 : 0.4}"/>
    <rect x="42" y="25" width="22" height="4" rx="2" fill="${MUTED}" fill-opacity=".6"/>
    <rect x="26" y="60" width="32" height="5" rx="2.5" fill="#402a47"/></g>`;
};
const mark = (x, y, s, c) => `<g transform="translate(${x} ${y}) scale(${s})"><path d="M10 12H38M24 12V38" fill="none" stroke="${c}" stroke-width="4.5" stroke-linecap="round"/><circle cx="10" cy="12" r="6" fill="${c}"/><circle cx="38" cy="12" r="6" fill="${c}"/><circle cx="24" cy="38" r="6" fill="${c}"/></g>`;

const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="630" viewBox="0 0 1200 630">
<defs>
  <radialGradient id="g1" cx="0.1" cy="0.05" r="0.7"><stop offset="0" stop-color="#7a2a72" stop-opacity=".75"/><stop offset="1" stop-color="${PLUM}" stop-opacity="0"/></radialGradient>
  <radialGradient id="g2" cx="0.85" cy="0.9" r="0.55"><stop offset="0" stop-color="${GOLD}" stop-opacity=".30"/><stop offset="1" stop-color="${GOLD}" stop-opacity="0"/></radialGradient>
  <radialGradient id="g3" cx="0.76" cy="0.5" r="0.3"><stop offset="0" stop-color="${GOLD}" stop-opacity=".22"/><stop offset="1" stop-color="${GOLD}" stop-opacity="0"/></radialGradient>
  <linearGradient id="t" x1="0" x2="1"><stop offset="0" stop-color="${GOLD}"/><stop offset="1" stop-color="${ROSE}"/></linearGradient>
  <radialGradient id="fadeg" cx="0.75" cy="0.5" r="0.6"><stop offset="0" stop-color="#fff"/><stop offset="1" stop-color="#000"/></radialGradient>
  <mask id="fade"><rect width="1200" height="630" fill="url(#fadeg)"/></mask>
  <filter id="b" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="14"/></filter>
</defs>
<rect width="1200" height="630" fill="${BG}"/>
<rect width="1200" height="630" fill="url(#g1)"/><rect width="1200" height="630" fill="url(#g2)"/><rect width="1200" height="630" fill="url(#g3)"/>
<g mask="url(#fade)" stroke="${FG}" stroke-opacity=".09" stroke-width="1">${grid.join("")}</g>
<g>${links}</g>
<circle cx="${hub.x}" cy="${hub.y}" r="70" fill="${GOLD}" fill-opacity=".35" filter="url(#b)"/>
${nodes.map(pc).join("")}
<circle cx="${hub.x}" cy="${hub.y}" r="52" fill="${BG}" stroke="${GOLD}" stroke-width="3"/>
<circle cx="${hub.x}" cy="${hub.y}" r="64" fill="none" stroke="${GOLD}" stroke-opacity=".25" stroke-width="2"/>
${mark(hub.x - 27, hub.y - 27, 1.15, GOLD)}
${mark(72, 62, 1.1, GOLD)}
<text x="132" y="96" font-family="Schibsted Grotesk" font-weight="700" font-size="40" fill="${FG}" letter-spacing="-1">TiDani</text>
<text x="72" y="318" font-family="Schibsted Grotesk" font-weight="700" font-size="104" fill="${FG}" letter-spacing="-5">AI which</text>
<text x="72" y="418" font-family="Schibsted Grotesk" font-weight="700" font-size="104" fill="${FG}" letter-spacing="-5">stays <tspan fill="url(#t)">private.</tspan></text>
<text x="76" y="500" font-family="Schibsted Grotesk" font-weight="700" font-size="28" fill="${MUTED}">Your files stay on your own computers.</text>
<rect x="72" y="548" width="148" height="38" rx="19" fill="${GOLD}" fill-opacity=".14" stroke="${GOLD}" stroke-opacity=".5"/>
<text x="146" y="574" text-anchor="middle" font-family="Schibsted Grotesk" font-weight="700" font-size="21" fill="${GOLD}">example.com</text>
</svg>`;

const png = new Resvg(svg, {
  font: { fontFiles: [join(BRAND, "fonts/SchibstedGrotesk-Bold.ttf")], loadSystemFonts: false, defaultFontFamily: "Schibsted Grotesk" },
}).render().asPng();
writeFileSync(OUT, png);
console.log(`og: wrote ${OUT} (${png.length} bytes)`);
