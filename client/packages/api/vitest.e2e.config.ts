import { defineConfig } from "vitest/config";

// Against the running e2e stack: one file, in order, with the stack's own pace.
export default defineConfig({
  test: { globals: true, environment: "node", include: ["e2e/**/*.e2e.test.ts"], testTimeout: 300_000, fileParallelism: false },
});
