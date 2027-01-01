import { defineConfig } from "vite";
import { resolve } from "node:path";
import { readFileSync } from "node:fs";

const licenses = [
  ["Bareed", "../LICENSE"],
  ["Noto Sans Arabic", "../website/fonts/OFL.txt"],
  ...[
    "@azure/msal-browser",
    "@azure/msal-common",
    "@fontsource-variable/inter",
    "react",
    "react-dom",
    "scheduler",
    "lucide-react",
  ].map((name) => [name, "node_modules/" + name + "/LICENSE"]),
];

export default defineConfig({
  plugins: [
    {
      name: "bareed-distribution-notices",
      generateBundle() {
        this.emitFile({
          type: "asset",
          fileName: "licenses.txt",
          source: licenses
            .map(([name, path]) => name + "\n" + readFileSync(path, "utf8"))
            .join("\n\n"),
        });
      },
    },
  ],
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
