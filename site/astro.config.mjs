import { defineConfig } from "astro/config";

// SITE_URL lives in src/data/site.ts; keep this value in step with it.
export default defineConfig({
  site: "https://example.com",
  output: "static",
  // pricing.html is served at /pricing, matching the canonical URLs.
  build: { format: "file", inlineStylesheets: "never" },
  trailingSlash: "never",
  // Never inline bundled <script>s (Astro inlines small ones by default): the CSP allows 'self'
  // scripts, so src/scripts/* must stay external files.
  vite: { build: { assetsInlineLimit: 0 } },
});
