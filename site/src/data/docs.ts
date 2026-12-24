import { getCollection, type CollectionEntry } from "astro:content";

export type DocEntry = CollectionEntry<"docs">;
export const SECTIONS = ["Start here", "Using TiDani", "Admins", "Trust"] as const;

/** All docs, ordered by section and then `order`. */
export async function orderedDocs(): Promise<DocEntry[]> {
  const all = await getCollection("docs");
  return all.sort(
    (a, b) =>
      SECTIONS.indexOf(a.data.section) - SECTIONS.indexOf(b.data.section) || a.data.order - b.data.order,
  );
}

export const docPath = (id: string) => `/docs/${id}`;
