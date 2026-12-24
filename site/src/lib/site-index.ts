// Build-time list of every public page, shared by sitemap.xml, llms.txt and llms-full.txt.
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { SITE_URL } from "../data/site";

export interface PageEntry { path: string; title: string; description: string; lastmod: string; }
export interface DocEntry extends PageEntry { id: string; body: string; section: string; order: number; }

const root = fileURLToPath(new URL("../..", import.meta.url));
const buildDate = new Date().toISOString().slice(0, 10);

export const abs = (path: string) => (path === "/" ? `${SITE_URL}/` : `${SITE_URL}${path}`);

/** Date (YYYY-MM-DD) of the last commit touching one of the files; the build date if git has none. */
function gitDate(...files: string[]): string {
  const found = files.filter((f) => existsSync(root + f));
  if (!found.length) return buildDate;
  try {
    const out = execFileSync("git", ["log", "-1", "--format=%cs", "--", ...found], { cwd: root, encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }).trim();
    return out || buildDate;
  } catch { return buildDate; }
}

const STATIC: { path: string; title: string; description: string; src: string[] }[] = [
  { path: "/", title: "Home", description: "What TiDani is: ask questions about your team's documents and get answers with sources, while your files stay on your own computers.", src: ["src/pages/index.astro", "src/data/site.ts"] },
  { path: "/pricing", title: "Pricing", description: "Plans and what each includes.", src: ["src/pages/pricing.astro", "src/data/plans.ts"] },
  { path: "/download", title: "Download", description: "Download the TiDani desktop app for Windows, macOS or Linux.", src: ["src/pages/download.astro", "src/data/downloads.ts"] },
  { path: "/privacy", title: "Privacy", description: "How TiDani handles your data.", src: ["src/pages/privacy.astro", "src/data/legal.ts"] },
  { path: "/privacy-policy", title: "Privacy policy", description: "The full privacy policy.", src: ["src/pages/privacy-policy.md", "src/pages/privacy-policy.astro", "src/data/legal.ts"] },
  { path: "/terms", title: "Terms", description: "The terms of use.", src: ["src/pages/terms.md", "src/pages/terms.astro", "src/data/legal.ts"] },
  { path: "/docs", title: "Docs", description: "Documentation for TiDani.", src: ["src/pages/docs/index.astro"] },
];

export const staticPages = (): PageEntry[] => STATIC.map((p) => ({ path: p.path, title: p.title, description: p.description, lastmod: gitDate(...p.src) }));

/** Every docs article, sorted by section then order then title. Empty if the collection does not exist yet. */
export async function docsPages(): Promise<DocEntry[]> {
  try {
    const { getCollection } = await import("astro:content");
    const entries = (await getCollection("docs" as never)) as any[];
    return entries.map((e) => {
      const d = e.data;
      const updated = d.updated instanceof Date ? d.updated.toISOString().slice(0, 10) : String(d.updated ?? buildDate).slice(0, 10);
      return { id: e.id as string, path: `/docs/${e.id}`, title: d.title, description: d.description ?? "", section: d.section ?? "", order: d.order ?? 0, lastmod: updated, body: e.body ?? "" };
    }).sort((a, b) => a.section.localeCompare(b.section) || a.order - b.order || a.title.localeCompare(b.title));
  } catch { return []; }
}
