import { defineConfig } from "vite";
import { resolve } from "node:path";

export default defineConfig({
  build: {
    rolldownOptions: {
      input: {
        index: resolve("index.html"),
        redirect: resolve("redirect.html"),
      },
    },
  },
  server: { fs: { allow: [resolve("."), resolve("../website")] } },
});
