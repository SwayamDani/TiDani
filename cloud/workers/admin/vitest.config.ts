import { cloudflareTest } from "@cloudflare/vitest-plugin";
import { defineConfig } from "vitest/config";

export default defineConfig({
  plugins: [cloudflareTest({
    wrangler: { configPath: "./wrangler.jsonc" },
    miniflare: {
      bindings: { ACCESS_TEAM_DOMAIN: "swarm-test.cloudflareaccess.com", ACCESS_AUD: "admin-aud" },
      // control's AdminApi, as a stand-in that records what it is asked.
      serviceBindings: { CONTROL: { name: "fake-control", entrypoint: "AdminApi" } },
      workers: [{ name: "fake-control", modules: true, compatibilityDate: "2026-10-01", scriptPath: "./test/fake-control.js" }],
    },
  })],
});
