// The desktop app's pages: the same screens as the website, built to dist/ and served by the
// main process at app://tidani (electron/protocol.ts sets their Content-Security-Policy).

import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

export default defineConfig({
  plugins: [react(), tailwindcss()],
  // Favicons, straight from the brand's generated files.
  publicDir: "../../../brand/web",
  base: "/",
  build: {
    sourcemap: "hidden",
    // Fonts stay files: the Content-Security-Policy allows fonts from the app only, not data: URLs.
    assetsInlineLimit: (file: string) => (/\.(woff2?|ttf|otf)$/.test(file) ? false : undefined),
  },
});
