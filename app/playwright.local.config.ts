import { defineConfig, devices } from "@playwright/test";
const PORT = 5791;
export default defineConfig({
  testDir: "./tests", workers: 1, fullyParallel: false, reporter: "list", timeout: 30_000, expect: { timeout: 8_000 },
  use: { baseURL: `http://localhost:${PORT}` },
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"], viewport: { width: 1280, height: 800 } } }],
  webServer: { command: `npx vite dev --port ${PORT} --strictPort`, url: `http://localhost:${PORT}`, reuseExistingServer: false, timeout: 60_000 },
});
