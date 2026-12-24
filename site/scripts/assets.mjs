// Copies brand assets into public/ (git-ignored; regenerated on every dev/build).
import { copyFileSync, mkdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");
const BRAND = join(ROOT, "../brand");
const copies = [
  ["fonts/SchibstedGrotesk-Variable.woff2", "fonts/SchibstedGrotesk-Variable.woff2"],
  ["fonts/FiraCode-Variable.woff2", "fonts/FiraCode-Variable.woff2"],
  ["fonts/SchibstedGrotesk-OFL.txt", "fonts/SchibstedGrotesk-OFL.txt"],
  ["fonts/FiraCode-OFL.txt", "fonts/FiraCode-OFL.txt"],
  ...["favicon.ico", "favicon.svg", "apple-touch-icon.png", "icon-192.png", "icon-512.png", "icon-maskable-512.png", "social-1200x630.png"]
    .map((f) => [`web/${f}`, f]),
  ["logos/logo-light.svg", "brand/logo-light.svg"],
  ["logos/logo-dark.svg", "brand/logo-dark.svg"],
  ["illustrations/not-found-light.svg", "brand/not-found-light.svg"],
  ["illustrations/not-found-dark.svg", "brand/not-found-dark.svg"],
];
for (const [from, to] of copies) {
  const dest = join(ROOT, "public", to);
  mkdirSync(dirname(dest), { recursive: true });
  copyFileSync(join(BRAND, from), dest);
}
