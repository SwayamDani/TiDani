import { defineCollection } from "astro:content";
import { glob } from "astro/loaders";
import { z } from "astro/zod";

// The Docs collection. Other builds (llms-full.txt, the sitemap) read this exact schema.
const docs = defineCollection({
  loader: glob({ pattern: "**/*.md", base: "./src/content/docs" }),
  schema: z.object({
    title: z.string(),
    description: z.string().max(160),
    section: z.enum(["Start here", "Using TiDani", "Admins", "Trust"]),
    order: z.number(),
    updated: z.coerce.date(),
  }),
});

export const collections = { docs };
