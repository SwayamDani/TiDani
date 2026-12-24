import { render } from "astro:content";
import { orderedDocs, docPath } from "../data/docs";

// Build-time search index for the docs sidebar: titles, descriptions and headings only.
export async function GET() {
  const docs = await orderedDocs();
  const index = await Promise.all(
    docs.map(async (d) => {
      const { headings } = await render(d);
      return {
        t: d.data.title,
        d: d.data.description,
        s: d.data.section,
        u: docPath(d.id),
        h: headings.filter((h) => h.depth === 2 || h.depth === 3).map((h) => ({ t: h.text, i: h.slug })),
      };
    }),
  );
  return new Response(JSON.stringify(index), { headers: { "Content-Type": "application/json; charset=utf-8" } });
}
