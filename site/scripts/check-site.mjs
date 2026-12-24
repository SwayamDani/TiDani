// Checks on the built site (run after `pnpm build`): node scripts/check-site.mjs
import { createHash } from "node:crypto";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const dist = join(root, "dist");
const SITE = (readFileSync(join(root, "src/data/site.ts"), "utf8").match(/SITE_URL\s*=\s*"([^"]+)"/) ?? [])[1];
const errors = [];
const fail = (check, msg) => { const e = `[${check}] ${msg}`; if (!errors.includes(e)) errors.push(e); };
const read = (p) => readFileSync(join(dist, p), "utf8");
const exists = (p) => existsSync(join(dist, p)) && statSync(join(dist, p)).isFile();

if (!existsSync(dist)) { console.error("dist/ not found: run `pnpm build` first."); process.exit(1); }
if (!SITE) { console.error("SITE_URL not found in src/data/site.ts"); process.exit(1); }

/** URL path to the built file that serves it (format 'file': /pricing is pricing.html). */
function fileFor(path) {
  path = decodeURIComponent(path);
  if (path === "/" || path === "") return "index.html";
  const p = path.replace(/^\//, "").replace(/\/$/, "");
  if (/\.[a-z0-9]+$/i.test(p) && exists(p)) return p;
  if (exists(p + ".html")) return p + ".html";
  if (exists(join(p, "index.html"))) return join(p, "index.html");
  return null;
}
const walk = (d) => readdirSync(join(dist, d), { withFileTypes: true }).flatMap((e) => (e.isDirectory() ? walk(join(d, e.name)) : [join(d, e.name)]));
const htmlFiles = walk("").filter((f) => f.endsWith(".html") && f !== "404.html");

// (a) sitemap
let sitemapUrls = [];
if (!exists("sitemap.xml")) fail("a", "dist/sitemap.xml is missing");
else {
  sitemapUrls = [...read("sitemap.xml").matchAll(/<loc>([^<]+)<\/loc>/g)].map((m) => m[1]);
  if (!sitemapUrls.length) fail("a", "sitemap.xml lists no URLs");
  for (const u of sitemapUrls) {
    if (!u.startsWith(SITE)) { fail("a", `sitemap URL not under ${SITE}: ${u}`); continue; }
    if (!fileFor(new URL(u).pathname)) fail("a", `sitemap URL has no built file: ${u}`);
  }
  if (sitemapUrls.some((u) => u.endsWith("/404"))) fail("a", "sitemap lists the 404 page");
}

// (b) robots.txt
if (!exists("robots.txt")) fail("b", "dist/robots.txt is missing");
else {
  const robots = read("robots.txt");
  if (!robots.includes(`Sitemap: ${SITE}/sitemap.xml`)) fail("b", `robots.txt must contain "Sitemap: ${SITE}/sitemap.xml"`);
  let ua = false;
  for (const raw of robots.split("\n")) {
    const line = raw.split("#")[0].trim();
    const m = line.match(/^([A-Za-z-]+):\s*(.*)$/);
    if (!m) continue;
    const k = m[1].toLowerCase();
    if (k === "user-agent") ua = m[2] === "*";
    else if (k === "disallow" && ua && m[2] !== "") {
      const hit = ["/sitemap.xml", ...sitemapUrls.map((u) => new URL(u).pathname)].filter((p) => p.startsWith(m[2]));
      if (hit.length) fail("b", `robots.txt "Disallow: ${m[2]}" blocks ${hit.join(", ")}`);
    }
  }
}

// (c) security.txt
if (!exists(".well-known/security.txt")) fail("c", "dist/.well-known/security.txt is missing");
else {
  const t = read(".well-known/security.txt");
  if (!/^Contact:\s*\S+/m.test(t)) fail("c", "security.txt has no Contact");
  const e = t.match(/^Expires:\s*(\S+)/m);
  if (!e) fail("c", "security.txt has no Expires");
  else if (!(Date.parse(e[1]) > Date.now())) fail("c", `security.txt Expires is not in the future: ${e[1]}`);
}

// (d) head tags
const count = (html, re) => (html.match(re) ?? []).length;
for (const f of htmlFiles) {
  const html = read(f);
  const links = [...html.matchAll(/<link\b[^>]*\brel="canonical"[^>]*>/g)].map((m) => m[0]);
  if (links.length !== 1) fail("d", `${f}: ${links.length} canonical links (need exactly 1)`);
  else {
    const href = (links[0].match(/href="([^"]*)"/) ?? [])[1] ?? "";
    if (!/^https?:\/\//.test(href) || !(href === SITE + "/" || href.startsWith(SITE + "/"))) fail("d", `${f}: canonical not absolute under ${SITE}: ${href}`);
    else if (!sitemapUrls.includes(href)) fail("d", `${f}: canonical ${href} is not in the sitemap`);
  }
  if (count(html, /<title[\s>]/g) !== 1) fail("d", `${f}: needs exactly one <title>`);
  if (count(html, /<meta\b[^>]*\bname="description"/g) !== 1) fail("d", `${f}: needs exactly one meta description`);
  if (!/<meta\b[^>]*\bproperty="og:image"[^>]*\bcontent="[^"]+"/.test(html)) fail("d", `${f}: og:image is missing`);
  // (h) the security headers allow stylesheets from the site only: no <style> blocks, no style="" attributes.
  if (/<style[\s>]/.test(html)) fail("h", `${f}: has an inline <style> block (the CSP refuses it; set build.inlineStylesheets to "never")`);
  if (/\sstyle="/.test(html)) fail("h", `${f}: has a style="" attribute (the CSP refuses it; use a class)`);
}
for (const u of sitemapUrls) {
  const f = fileFor(new URL(u).pathname);
  if (f && f.endsWith(".html") && !new RegExp(`rel="canonical"[^>]*href="${u.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}"`).test(read(f))) fail("d", `${f}: canonical does not equal its sitemap URL ${u}`);
}

// (e) llms
for (const f of ["llms.txt", "llms-full.txt"]) if (!exists(f)) fail("e", `dist/${f} is missing`);
if (exists("llms.txt")) {
  for (const m of read("llms.txt").matchAll(/\]\((https?:\/\/[^)\s]+)\)/g)) {
    const u = new URL(m[1]);
    if (u.origin === SITE && !fileFor(u.pathname)) fail("e", `llms.txt links to ${m[1]}, which is not built`);
  }
}

// (f) scripts, and inline scripts pinned in _headers
const headers = exists("_headers") ? read("_headers") : "";
if (!headers) fail("f", "dist/_headers is missing");
for (const f of htmlFiles.concat("404.html")) {
  const html = read(f);
  for (const m of html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/g)) {
    const src = (m[1].match(/\bsrc="([^"]*)"/) ?? [])[1];
    if (src) {
      if (!(src.startsWith("/") && !src.startsWith("//")) && !src.startsWith("https://static.cloudflareinsights.com/")) fail("f", `${f}: script from other host: ${src}`);
    } else if (!/type="application\/ld\+json"/.test(m[1])) {
      const h = "sha256-" + createHash("sha256").update(m[2]).digest("base64");
      if (!headers.includes(`'${h}'`)) fail("f", `${f}: inline script hash '${h}' is not in public/_headers CSP`);
    }
  }
}

// (g) internal links
for (const f of htmlFiles.concat("404.html")) {
  for (const m of read(f).matchAll(/\b(?:href|src)="([^"]*)"/g)) {
    let h = m[1].trim();
    if (!h || h.startsWith("#") || /^(mailto:|tel:|data:|javascript:)/i.test(h)) continue;
    if (h.startsWith("//")) continue;
    if (/^https?:/i.test(h)) { if (!h.startsWith(SITE + "/") && h !== SITE) continue; h = h.slice(SITE.length) || "/"; }
    if (!h.startsWith("/")) { fail("g", `${f}: relative link "${h}" (use absolute paths)`); continue; }
    const path = h.split("#")[0].split("?")[0];
    if (!fileFor(path)) fail("g", `${f}: broken internal link ${h}`);
  }
}

if (errors.length) {
  console.error(`check-site: ${errors.length} problem(s)\n` + errors.map((e) => "  " + e).join("\n"));
  process.exit(1);
}
console.log(`check-site: ok (${htmlFiles.length} pages, ${sitemapUrls.length} sitemap URLs)`);
