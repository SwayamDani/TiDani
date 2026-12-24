import type { APIRoute } from "astro";
import { SITE_NAME, SITE_URL } from "../data/site";
import { abs, docsPages, staticPages } from "../lib/site-index";

export const GET: APIRoute = async () => {
  const main = staticPages().filter((p) => p.path !== "/docs");
  const docs = await docsPages();
  const sections = new Map<string, typeof docs>();
  for (const d of docs) sections.set(d.section || "Docs", [...(sections.get(d.section || "Docs") ?? []), d]);
  const lines = [
    `# ${SITE_NAME}`, "",
    `> ${SITE_NAME} lets a team ask questions about its own documents in plain words and get answers with the sources shown. The files stay on the team's own computers; they are not uploaded to be stored.`, "",
    "## Main pages", "",
    ...main.map((p) => `- [${p.title}](${abs(p.path)}): ${p.description}`), "",
    "## Documentation", "",
    `- [Docs index](${abs("/docs")}): All documentation.`, "",
  ];
  for (const [name, list] of sections) {
    lines.push(`### ${name}`, "", ...list.map((d) => `- [${d.title}](${SITE_URL}/docs/${d.id}.md): ${d.description}`), "");
  }
  lines.push("## Optional", "", `- [All documentation as one text file](${abs("/llms-full.txt")}): Every docs article, concatenated.`, "");
  return new Response(lines.join("\n"), { headers: { "Content-Type": "text/plain; charset=utf-8" } });
};
