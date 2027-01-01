import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

const root = process.argv[2];
const asset = (name) => readFileSync(join(root, "dist", name), "utf8");
const config = JSON.parse(readFileSync(join(root, "wrangler.jsonc"), "utf8"));
assert.deepEqual(readdirSync(root).sort(), ["dist", "wrangler.jsonc"]);
assert.equal(config.name, "bareed-web");
assert.equal(config.workers_dev, false);
assert.equal(config.preview_urls, false);
assert.deepEqual(config.routes, [
  { pattern: "app.bareed.hamzalabs.dev", custom_domain: true },
]);
assert.equal(config.main, undefined);
assert.deepEqual(config.assets, {
  directory: "./dist",
  html_handling: "none",
  not_found_handling: "none",
});
assert.deepEqual(readdirSync(join(root, "dist")).sort(), [
  "_headers",
  "_redirects",
  "assets",
  "config.json",
  "index.html",
  "licenses.txt",
  "redirect.html",
]);
assert.deepEqual(JSON.parse(asset("config.json")), { clientId: "" });
for (const name of ["index.html", "redirect.html"]) {
  const html = asset(name);
  assert.match(html, /Content-Security-Policy/);
  const script = html.match(/<script[^>]+src="\/(assets\/[^"]+\.js)"/);
  assert.ok(script && asset(script[1]).length > 0, name);
}
const notices = asset("licenses.txt");
for (const name of [
  "Bareed",
  "Noto Sans Arabic",
  "@azure/msal-common",
  "scheduler",
  ...Object.keys(JSON.parse(readFileSync("package.json", "utf8")).dependencies),
]) {
  assert.ok(notices.includes(name + "\n"), "Missing notice for " + name);
}
