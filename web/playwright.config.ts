import { defineConfig } from "@playwright/test";

export default defineConfig({
  testDir: "tests",
  use: {
    baseURL: "http://localhost:4173",
    serviceWorkers: "block",
    screenshot: "only-on-failure",
  },
  webServer: {
    cwd: process.env.BAREED_WEB_PACKAGE,
    command:
      "wrangler dev --local --config wrangler.jsonc --ip 127.0.0.1 --port 4173",
    env: { WRANGLER_SEND_METRICS: "false" },
    url: "http://localhost:4173",
    reuseExistingServer: false,
  },
  reporter: "list",
  workers: 2,
});
