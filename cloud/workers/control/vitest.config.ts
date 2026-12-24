import { fileURLToPath } from "node:url";
import { cloudflareTest, readD1Migrations } from "@cloudflare/vitest-plugin";
import { defineConfig } from "vitest/config";

export default defineConfig(async () => {
  const migrations = await readD1Migrations(fileURLToPath(new URL("../../migrations/directory", import.meta.url)));
  return {
    plugins: [
      cloudflareTest({
        wrangler: { configPath: "./wrangler.jsonc" },
        miniflare: {
          // The query Worker's script, as control binds it by name (test/fake-query.js).
          workers: [{
            name: "swarm-query",
            modules: true,
            scriptPath: fileURLToPath(new URL("./test/fake-query.js", import.meta.url)),
            compatibilityDate: "2026-10-01",
            durableObjects: { QUERY: { className: "QueryDO", useSQLite: true }, EVENTS: { className: "EventsDO", useSQLite: true } },
            queueConsumers: { "swarm-query-events": { maxBatchTimeout: 0.05 } },
          }],
          durableObjects: { EVENTS: { className: "EventsDO", scriptName: "swarm-query", useSQLite: true } },
          bindings: {
            MASTER_KEY: "ab".repeat(32),
            EMAIL_INDEX_KEY: "cd".repeat(32),
            GOOGLE_CLIENT_ID: "google-client", GOOGLE_CLIENT_SECRET: "google-secret",
            PUBLIC_BASE_URL: "https://api.test",
            TEST_MIGRATIONS: migrations,
          },
        },
      }),
    ],
    test: { setupFiles: ["./test/apply-migrations.ts"] },
  };
});
