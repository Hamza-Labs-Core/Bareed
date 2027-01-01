import { defineConfig } from "@playwright/test";

export default defineConfig({
  testDir: "tests",
  use: {
    baseURL: "http://localhost:4173",
    serviceWorkers: "block",
    screenshot: "only-on-failure",
  },
  webServer: {
    command: "npm exec -- vite preview --port 4173 --strictPort",
    url: "http://localhost:4173",
    reuseExistingServer: false,
  },
  reporter: "list",
  workers: 2,
});
