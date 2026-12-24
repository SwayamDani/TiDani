import type { APIRoute } from "astro";
import { orderedDocs } from "../../data/docs";

export async function getStaticPaths() {
  const docs = await orderedDocs();
  return docs.map((entry) => ({ params: { slug: entry.id }, props: { entry } }));
}

export const GET: APIRoute = ({ props }) => {
  const { entry } = props as { entry: Awaited<ReturnType<typeof orderedDocs>>[number] };
  const body = `# ${entry.data.title}\n\n> ${entry.data.description}\n\n${entry.body ?? ""}`.trimEnd() + "\n";
  return new Response(body, { headers: { "Content-Type": "text/markdown; charset=utf-8" } });
};
