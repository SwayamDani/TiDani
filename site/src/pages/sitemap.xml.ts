import type { APIRoute } from "astro";
import { abs, docsPages, staticPages } from "../lib/site-index";

export const GET: APIRoute = async () => {
  const pages = [...staticPages(), ...(await docsPages())];
  const body = pages.map((p) => `  <url><loc>${abs(p.path)}</loc><lastmod>${p.lastmod}</lastmod></url>`).join("\n");
  return new Response(`<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n${body}\n</urlset>\n`, { headers: { "Content-Type": "application/xml" } });
};
