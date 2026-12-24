import type { APIRoute } from "astro";
import { SECURITY_EMAIL, SECURITY_TXT_PATH, SITE_URL } from "../../data/site";

// RFC 9116. Expires is set at build time, so every deploy refreshes it.
export const GET: APIRoute = () => {
  const expires = new Date(Date.now() + 360 * 24 * 3600 * 1000).toISOString().replace(/\.\d+Z$/, "Z");
  const body = [
    `Contact: mailto:${SECURITY_EMAIL}`,
    `Expires: ${expires}`,
    "Preferred-Languages: en",
    `Canonical: ${SITE_URL}${SECURITY_TXT_PATH}`,
    `Policy: ${SITE_URL}/docs/report-a-security-issue`,
    "",
  ].join("\n");
  return new Response(body, { headers: { "Content-Type": "text/plain; charset=utf-8" } });
};
