// Rebuilds the corpus from pinned upstream sources. Not run in CI: the
// generated HTML and the browser references are committed.
//
//   npm install mjml@4 inky@1.4.2 juice foundation-emails@2.4.0
//   node tools/build.mjs            (from docs/design/rendering/corpus)
//
// Neutralisation is mechanical and limited to what would need the network:
// placeholder image URLs become data: PNGs of the same pixel size, and web
// font links are removed. Nothing else in an upstream template is edited.
import fs from 'node:fs';
import path from 'node:path';
import zlib from 'node:zlib';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const require = createRequire(path.join(process.cwd(), 'x.js'));
const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const raw = (repo, sha, file) => `https://raw.githubusercontent.com/${repo}/${sha}/${file}`;

const crcTable = Array.from({ length: 256 }, (_, n) => {
  for (let k = 0; k < 8; k++) n = n & 1 ? 0xedb88320 ^ (n >>> 1) : n >>> 1;
  return n >>> 0;
});
function chunk(type, data) {
  const body = Buffer.concat([Buffer.from(type), data]);
  let crc = 0xffffffff;
  for (const b of body) crc = crcTable[(crc ^ b) & 255] ^ (crc >>> 8);
  const out = Buffer.alloc(body.length + 8);
  out.writeUInt32BE(data.length, 0);
  body.copy(out, 4);
  out.writeUInt32BE((crc ^ 0xffffffff) >>> 0, body.length + 4);
  return out;
}
// A one-colour indexed PNG: a few hundred bytes at any size.
function png(width, height, rgb) {
  const head = Buffer.alloc(13);
  head.writeUInt32BE(width, 0);
  head.writeUInt32BE(height, 4);
  head.set([8, 3, 0, 0, 0], 8);
  const rows = Buffer.alloc((width + 1) * height);
  return Buffer.concat([
    Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    chunk('IHDR', head),
    chunk('PLTE', Buffer.from(rgb, 'hex')),
    chunk('IDAT', zlib.deflateSync(rows, { level: 9 })),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}
export function neutralise(html) {
  return html
    .replace(/https?:\/\/(?:via\.placeholder\.com|placehold\.it)\/(\d+)(?:x(\d+))?(?:\/([0-9a-fA-F]{6}))?(?:\/[0-9a-fA-F]{6})?/g,
      (_, w, h, bg) => `data:image/png;base64,${png(+w, +(h || w), bg || 'cccccc').toString('base64')}`)
    .replace(/<link[^>]*fonts\.googleapis\.com[^>]*>/g, '')
    .replace(/@import url\([^)]*fonts\.googleapis\.com[^)]*\);?/g, '');
}
async function upstream(repo, sha, file) {
  const res = await fetch(raw(repo, sha, file));
  if (!res.ok) throw new Error(`${repo}/${file}: ${res.status}`);
  return res.text();
}
const write = (name, html) => fs.writeFileSync(path.join(root, name), neutralise(html).replace(/\r\n/g, '\n'));

// `--local` rebuilds only the pages written for this corpus, without the network.
if (!process.argv.includes('--local')) {
const CERBERUS = 'af3cec9dd12fbbea0c6e9a1b0bf82a0479726957';
for (const kind of ['hybrid', 'fluid', 'responsive'])
  write(`cerberus-${kind}.html`, await upstream('TedGoas/Cerberus', CERBERUS, `cerberus-${kind}.html`));
write('boilerplate-inlined.html', await upstream('leemunroe/responsive-html-email-template',
  '60b5b6ddf9600e4b7d7e1ef60e5a3a8f1e56e186', 'email-inlined.html'));

const mjml = require('mjml');
for (const name of ['two-column', 'three-column', 'hero', 'social', 'rtl']) {
  const out = mjml(fs.readFileSync(path.join(root, 'src', `mjml-${name}.mjml`), 'utf8'), { validationLevel: 'strict' });
  if (out.errors.length) throw new Error(JSON.stringify(out.errors));
  write(`mjml-${name}.html`, out.html);
}

const { Inky } = require('inky');
const juiceModule = require('juice');
const juice = typeof juiceModule === 'function' ? juiceModule : juiceModule.default || juiceModule.juice;
const foundation = path.dirname(require.resolve('foundation-emails/package.json'));
const css = fs.readFileSync(path.join(foundation, 'dist', 'foundation-emails.css'), 'utf8');
for (const name of ['hero', 'sidebar', 'order']) {
  const source = fs.readFileSync(path.join(foundation, 'templates', `${name}.html`), 'utf8');
  const own = [...source.matchAll(/<style[^>]*>([\s\S]*?)<\/style>/g)].map((m) => m[1]).join('\n');
  const body = new Inky().releaseTheKraken(source.replace(/<style[^>]*>[\s\S]*?<\/style>/g, ''));
  const page = `<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" "http://www.w3.org/TR/xhtml1/DTD/xhtml1-strict.dtd">
<html xmlns="http://www.w3.org/1999/xhtml" lang="en" xml:lang="en"><head>
<meta http-equiv="Content-Type" content="text/html; charset=utf-8"><meta name="viewport" content="width=device-width">
<title>Foundation ${name}</title><style>${css}\n${own}</style></head>
<body><table class="body"><tr><td class="center" align="center" valign="top"><center>${body}</center></td></tr></table></body></html>`;
  write(`foundation-${name}.html`, juice(page, { preserveMediaQueries: true, removeStyleTags: true, applyAttributesTableElements: false }));
}

}

const own = fs.readdirSync(path.join(root, 'src')).filter((f) => f.endsWith('.html')).map((f) => f.slice(0, -5));
for (const name of own)
  write(`${name}.html`, fs.readFileSync(path.join(root, 'src', `${name}.html`), 'utf8'));
console.log(fs.readdirSync(root).filter((f) => f.endsWith('.html')).join('\n'));
