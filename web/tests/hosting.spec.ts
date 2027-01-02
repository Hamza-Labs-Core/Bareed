import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test, expect } from "@playwright/test";

// The files that Wrangler serves, as in playwright.config.ts.
const dist = join(process.env.BAREED_WEB_PACKAGE ?? ".", "dist");

test("Wrangler serves the checked mailbox, bridge and config in place", async ({
  request,
}) => {
  for (const [path, file] of [
    ["/", "index.html"],
    ["/index.html", "index.html"],
    ["/redirect.html", "redirect.html"],
    ["/redirect.html?code=synthetic&state=test", "redirect.html"],
    ["/config.json", "config.json"],
  ]) {
    const response = await request.get(path, { maxRedirects: 0 });
    expect(response.status(), path).toBe(200);
    expect(await response.body(), path).toEqual(readFileSync(join(dist, file)));
    const headers = response.headers();
    expect(headers["cache-control"], path).toBe("no-store");
    if (file === "config.json") {
      expect(headers["content-type"]).toMatch(/^application\/json\b/);
      continue;
    }
    expect(headers["content-type"]).toMatch(/^text\/html\b/);
    const policy = headers["content-security-policy"];
    expect(policy, path).toContain("worker-src 'none'");
    if (file === "redirect.html") {
      expect(policy).toContain("frame-ancestors 'self'");
      expect(policy).not.toContain("frame-ancestors 'none'");
      expect(headers["cross-origin-opener-policy"]).toBeUndefined();
      expect(headers["x-frame-options"]).toBeUndefined();
    } else {
      expect(policy, path).toContain("frame-ancestors 'none'");
    }
  }
});

test("Wrangler has no extension aliases, SPA fallback or public host files", async ({
  request,
}) => {
  for (const path of [
    "/redirect",
    "/redirect/",
    "/index",
    "/config",
    "/missing",
    "/sw.js",
    "/service-worker.js",
    "/_headers",
    "/_redirects",
    "/wrangler.jsonc",
  ]) {
    const response = await request.get(path, {
      maxRedirects: 0,
      headers: { accept: "text/html", "sec-fetch-mode": "navigate" },
    });
    expect(response.status(), path).toBe(404);
  }
});
