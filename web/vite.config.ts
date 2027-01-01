import { defineConfig } from "vite";
import { resolve } from "node:path";

export default defineConfig({
  build: {
    // Keep the logo on the app origin under our self-only image policy.
    assetsInlineLimit: 0,
    rolldownOptions: {
      input: {
        index: resolve("index.html"),
        redirect: resolve("redirect.html"),
      },
    },
  },
  server: { fs: { allow: [resolve("."), resolve("../website")] } },
});
