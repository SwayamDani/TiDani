import { defineConfig, devices } from "@playwright/test";

// The built web app, served by `vite preview`, with the API stubbed in each test: these check
// layout and accessibility at every screen size, not the cloud (packages/api's e2e suite does).
export default defineConfig({
  testDir: "e2e",
  fullyParallel: true,
  forbidOnly: process.env["CI"] !== undefined,
  reporter: process.env["CI"] === undefined ? "list" : [["list"], ["github"]],
  use: {
    baseURL: "http://localhost:4173",
    ...devices["Desktop Chrome"],
    // A fake microphone and camera, for the voice test.
    launchOptions: { args: ["--use-fake-ui-for-media-stream", "--use-fake-device-for-media-stream"] },
  },
  webServer: {
    command: "vite build && vite preview --port 4173 --strictPort",
    env: { VITE_API_URL: "http://localhost:4173/api" },
    url: "http://localhost:4173",
    reuseExistingServer: process.env["CI"] === undefined,
    timeout: 120_000,
  },
});
