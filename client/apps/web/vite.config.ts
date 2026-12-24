import { readFileSync } from "node:fs";

import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig, loadEnv, type Plugin } from "vite";

// `pnpm dev` with VITE_API_URL=http://localhost:5173/api reaches the API through this
// server, so a local stack (e2e/, on 127.0.0.1:28787 by default) needs no CORS entry for it.
// The stack checks a cookie refresh's Origin against its WEB_BASE_URL, so requests say that.
const API_PROXY = process.env["API_PROXY"] ?? "http://127.0.0.1:28787";
const STACK_WEBSITE = process.env["STACK_WEBSITE"] ?? "http://127.0.0.1:3000";

/**
 * dist/_headers, which the website's Worker (wrangler.jsonc) serves with every file: a strict
 * Content-Security-Policy that lets the page reach only itself and the API, no framing, and
 * long caching for the hashed assets only.
 */
function securityHeaders(apiUrl: string, indexed: boolean): Plugin {
  const api = new URL(apiUrl, "http://localhost").origin;
  const sockets = api.replace(/^http/, "ws");
  const csp = [
    "default-src 'self'",
    "script-src 'self'",
    "style-src 'self'",
    "img-src 'self' data: blob:",
    "font-src 'self'",
    "media-src 'self' blob:",
    `connect-src 'self' ${api} ${sockets}`,
    "object-src 'none'",
    "base-uri 'none'",
    "form-action 'self'",
    "frame-ancestors 'none'",
  ].join("; ");
  return {
    name: "tidani-security-headers",
    apply: "build",
    generateBundle() {
      this.emitFile({
        type: "asset",
        fileName: "_headers",
        source: `/*
  Content-Security-Policy: ${csp}
  Strict-Transport-Security: max-age=31536000; includeSubDomains
  X-Content-Type-Options: nosniff
  Referrer-Policy: strict-origin-when-cross-origin
  Permissions-Policy: camera=(), geolocation=(), microphone=(self), payment=()
  Cross-Origin-Opener-Policy: same-origin
  Cache-Control: no-cache${indexed ? "" : "\n  X-Robots-Tag: noindex, nofollow"}

/assets/*
  Cache-Control: public, max-age=31536000, immutable
`,
      });
      // Sourcemaps stay in the build for error reports; the Worker doesn't upload or serve them.
      this.emitFile({ type: "asset", fileName: ".assetsignore", source: "*.map\n" });
    },
  };
}

// The installed app's colours: the light page and the brand's plum.
const tokens = JSON.parse(readFileSync(new URL("../../../brand/tokens.json", import.meta.url), "utf8")) as {
  color: { light: { bg: string } };
  brand: { plum: string };
};

// Where to report a vulnerability, in /.well-known/security.txt (RFC 9116).
const SECURITY_CONTACT = "mailto:security@example.com";

/**
 * The files crawlers, scanners and browsers ask for by name. Only a production build may be
 * indexed, and then only the screens anyone can open; every other build (staging) asks
 * crawlers to keep out entirely, and its pages say noindex (securityHeaders).
 */
function siteFiles(indexed: boolean): Plugin {
  return {
    name: "tidani-site-files",
    apply: "build",
    generateBundle() {
      const robots = indexed
        ? "User-agent: *\nAllow: /sign-in\nAllow: /sign-up\nDisallow: /\n"
        : "User-agent: *\nDisallow: /\n";
      this.emitFile({ type: "asset", fileName: "robots.txt", source: robots });
      // RFC 9116 wants an expiry under a year away; each deploy moves it on.
      const expires = new Date(Date.now() + 360 * 24 * 60 * 60 * 1000).toISOString().replace(/\.\d+Z$/, "Z");
      this.emitFile({
        type: "asset",
        fileName: ".well-known/security.txt",
        source: `Contact: ${SECURITY_CONTACT}\nExpires: ${expires}\nPreferred-Languages: en\n`,
      });
      this.emitFile({
        type: "asset",
        fileName: "manifest.webmanifest",
        source: `${JSON.stringify(
          {
            name: "TiDani",
            short_name: "TiDani",
            start_url: "/",
            scope: "/",
            display: "standalone",
            background_color: tokens.color.light.bg,
            theme_color: tokens.brand.plum,
            icons: [
              { src: "/icon-192.png", sizes: "192x192", type: "image/png" },
              { src: "/icon-512.png", sizes: "512x512", type: "image/png" },
              { src: "/icon-maskable-512.png", sizes: "512x512", type: "image/png", purpose: "maskable" },
            ],
          },
          null,
          2,
        )}\n`,
      });
    },
  };
}

export default defineConfig(({ mode }) => {
  const env = loadEnv(mode, process.cwd(), "VITE_");
  // `vite build --mode staging` (deploy:staging) is kept out of search results.
  const indexed = mode === "production";
  return {
    plugins: [
      react(),
      tailwindcss(),
      securityHeaders(env["VITE_API_URL"] ?? "https://api-staging.example.com", indexed),
      siteFiles(indexed),
    ],
    server: {
      // The brand's fonts and tokens live outside this app.
      fs: { allow: ["../../.."] },
      proxy: {
        "/api": {
          target: API_PROXY,
          changeOrigin: true,
          ws: true,
          rewrite: (path) => path.replace(/^\/api/, ""),
          // The refresh cookie is the stack's for /auth: here that is /api/auth.
          cookiePathRewrite: { "/auth": "/api/auth" },
          configure: (proxy) => {
            proxy.on("proxyReq", (req) => {
              if (req.getHeader("origin") !== undefined) req.setHeader("origin", STACK_WEBSITE);
            });
            proxy.on("proxyReqWs", (req) => { req.removeHeader("origin"); });
          },
        },
      },
    },
    // Favicons and touch icons, straight from the brand's generated files.
    publicDir: "../../../brand/web",
    // Made for debugging and error reports, not pointed to from the served files.
    build: {
      sourcemap: "hidden",
      // Fonts stay files: the Content-Security-Policy allows fonts from the site only, not data: URLs.
      assetsInlineLimit: (file: string) => (/\.(woff2?|ttf|otf)$/.test(file) ? false : undefined),
    },
  };
});
