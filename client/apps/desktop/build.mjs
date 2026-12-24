// The main process and the preload script, bundled for Electron: CommonJS, one file each, with
// @tidani/api's code included. The API's address and the allowed link hosts are fixed at build
// time, from the same VITE_ variables the renderer's build reads.

import { build } from "esbuild";
import process from "node:process";

const apiUrl = process.env.VITE_API_URL ?? "https://api-staging.example.com";
const linkHosts = process.env.VITE_ALLOWED_LINK_HOSTS ?? "";

const common = {
  bundle: true,
  platform: "node",
  format: "cjs",
  target: "node22",
  external: ["electron"],
  sourcemap: "linked",
  logLevel: "info",
};

await build({
  ...common,
  entryPoints: { main: "electron/main.ts" },
  outExtension: { ".js": ".cjs" },
  outdir: "dist-electron",
  // electron-updater is required at run time from node_modules, as electron-builder packs it.
  external: ["electron", "electron-updater"],
  define: { __API_URL__: JSON.stringify(apiUrl), __LINK_HOSTS__: JSON.stringify(linkHosts) },
});

// A sandboxed preload may require only "electron": everything else is bundled in.
await build({ ...common, entryPoints: { preload: "electron/preload.ts" }, outExtension: { ".js": ".cjs" }, outdir: "dist-electron" });
