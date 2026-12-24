import type { APIRoute } from "astro";
import { SITE_NAME } from "../data/site";
import { abs, docsPages } from "../lib/site-index";

export const GET: APIRoute = async () => {
  const docs = await docsPages();
  const parts = docs.map((d) => `# ${d.title}\n\nURL: ${abs(d.path)}\n\n${d.body.trim()}\n`);
  return new Response(`# ${SITE_NAME} documentation\n\n${parts.join("\n---\n\n")}`, { headers: { "Content-Type": "text/plain; charset=utf-8" } });
};
