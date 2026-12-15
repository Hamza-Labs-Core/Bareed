// Captures reference boxes from headless Edge or Chromium at 680 CSS pixels.
// The JSON under reference/ is committed, so CI never needs a browser.
//
//   node tools/capture.mjs [--shots <dir>] [name ...]     (from docs/design/rendering/corpus)
//
// Every page is rendered with the two bundled fonts (Arimo for Latin, Noto
// Sans Arabic as fallback), so a reference does not depend on the fonts of
// the machine that captured it. The gate test measures text with the same
// two files.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawn } from 'node:child_process';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const repo = path.resolve(root, '..', '..', '..', '..');
const WIDTH = 680;
const browser = process.env.GATE_BROWSER || [
  'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
  'C:/Program Files/Microsoft/Edge/Application/msedge.exe',
  'C:/Program Files/Google/Chrome/Application/chrome.exe',
  '/usr/bin/chromium', '/usr/bin/google-chrome',
].find((p) => fs.existsSync(p));
if (!browser) throw new Error('set GATE_BROWSER to an Edge or Chromium binary');

const font = (file) => `data:font/ttf;base64,${fs.readFileSync(file).toString('base64')}`;
const css = `<style id="gate-fonts">
@font-face{font-family:"Gate";font-weight:400;src:url(${font(path.join(root, 'fonts', 'Arimo-Regular.ttf'))})}
@font-face{font-family:"Gate";font-weight:700;src:url(${font(path.join(root, 'fonts', 'Arimo-Bold.ttf'))})}
@font-face{font-family:"GateArabic";font-weight:100 900;src:url(${font(path.join(repo, 'assets', 'fonts', 'NotoSansArabic-Variable.ttf'))})}
*{font-family:"Gate","GateArabic" !important}
</style>`;

// Runs in the page. Text is grouped by its nearest non-inline ancestor.
function probe() {
  const hex = (c) => {
    const m = c.match(/rgba?\(([^)]+)\)/);
    if (!m) return null;
    const p = m[1].split(',').map((s) => parseFloat(s));
    if (p.length > 3 && p[3] < 0.05) return null;
    return '#' + p.slice(0, 3).map((n) => Math.round(n).toString(16).padStart(2, '0')).join('');
  };
  const rect = (r) => ({ x: +r.left.toFixed(2), y: +(r.top + scrollY).toFixed(2), w: +r.width.toFixed(2), h: +r.height.toFixed(2) });
  const shown = (el) => {
    for (let e = el; e && e.nodeType === 1; e = e.parentElement) {
      const s = getComputedStyle(e);
      if (s.display === 'none' || s.visibility === 'hidden' || +s.opacity === 0) return false;
      const r = e.getBoundingClientRect();
      if (s.overflow !== 'visible' && (r.width < 1 || r.height < 1)) return false;
    }
    return true;
  };
  const out = { width: innerWidth, height: 0, images: [], texts: [], paints: [] };
  for (const img of document.images) {
    if (!shown(img)) continue;
    const r = img.getBoundingClientRect();
    if (r.width <= 1.5 && r.height <= 1.5) continue;
    out.images.push(rect(r));
  }
  const container = (node) => {
    for (let e = node.parentElement; e; e = e.parentElement) {
      if (getComputedStyle(e).display !== 'inline') return e;
    }
    return document.body;
  };
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  let group = null;
  const flush = () => {
    if (group && group.text.trim() && group.w > 0 && group.h > 0) {
      // One box per line: the gate holds every line to its place, not only the block.
      const lines = [];
      for (const r of group.rects.sort((a, b) => a.top - b.top || a.left - b.left)) {
        const last = lines[lines.length - 1];
        const mid = (r.top + r.bottom) / 2;
        if (last && mid > last.top && mid < last.bottom) {
          last.left = Math.min(last.left, r.left); last.right = Math.max(last.right, r.right);
          last.top = Math.min(last.top, r.top); last.bottom = Math.max(last.bottom, r.bottom);
        } else lines.push({ left: r.left, top: r.top, right: r.right, bottom: r.bottom });
      }
      out.texts.push({
        lines: lines.map((l) => ({ x: +l.left.toFixed(2), y: +l.top.toFixed(2), w: +(l.right - l.left).toFixed(2), h: +(l.bottom - l.top).toFixed(2) })),
        link: group.link,
        text: group.text.replace(/\s+/g, ' ').trim(), tag: group.el.tagName.toLowerCase(),
        x: +group.x.toFixed(2), y: +group.y.toFixed(2), w: +group.w.toFixed(2), h: +group.h.toFixed(2),
        box: rect(group.el.getBoundingClientRect()), size: group.size, color: group.color,
      });
    }
    group = null;
  };
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    if (!node.nodeValue.trim() || !shown(node.parentElement)) continue;
    const range = document.createRange();
    range.selectNodeContents(node);
    const rects = [...range.getClientRects()].filter((r) => r.width > 0 && r.height > 0);
    if (!rects.length) continue;
    const el = container(node);
    if (!group || group.el !== el) {
      flush();
      // Size and colour are those of the first glyphs, which a link or a span may set.
      const own = getComputedStyle(node.parentElement);
      group = { el, text: '', rects: [], link: false, size: parseFloat(own.fontSize), color: hex(own.color), x: Infinity, y: Infinity, r: -Infinity, b: -Infinity, w: 0, h: 0 };
    }
    group.text += node.nodeValue;
    group.link = group.link || !!node.parentElement.closest('a[href]');
    for (const r of rects) {
      group.rects.push({ left: r.left, right: r.right, top: r.top + scrollY, bottom: r.bottom + scrollY });
      group.x = Math.min(group.x, r.left);
      group.y = Math.min(group.y, r.top + scrollY);
      group.r = Math.max(group.r, r.right);
      group.b = Math.max(group.b, r.bottom + scrollY);
    }
    group.w = group.r - group.x;
    group.h = group.b - group.y;
  }
  flush();
  for (const el of document.body.querySelectorAll('*')) {
    if (el.id === 'gate-fonts' || el.tagName === 'SCRIPT' || el.tagName === 'STYLE' || !shown(el)) continue;
    // The page background is recorded as `paper`. In quirks mode the body fills the viewport.
    const r = el.getBoundingClientRect();
    if (r.width < 1 || r.height < 1) continue;
    const s = getComputedStyle(el);
    const bg = hex(s.backgroundColor);
    const image = s.backgroundImage !== 'none';
    const border = ['Top', 'Right', 'Bottom', 'Left'].map((side) =>
      s[`border${side}Style`] !== 'none' && hex(s[`border${side}Color`]) ? parseFloat(s[`border${side}Width`]) : 0);
    if (!bg && !image && !border.some((n) => n > 0)) continue;
    out.paints.push({
      ...rect(r), tag: el.tagName.toLowerCase(), bg, image, border,
      stroke: border.some((n) => n > 0) ? hex(s[`border${['Top', 'Right', 'Bottom', 'Left'][border.findIndex((n) => n > 0)]}Color`]) : null,
      radius: parseFloat(s.borderTopLeftRadius) || 0,
    });
  }
  const body = getComputedStyle(document.body);
  // Content height, independent of the viewport and of height:100% resets.
  out.height = Math.ceil(Math.max(0, ...[...out.images, ...out.texts, ...out.paints].map((r) => r.y + r.h)));
  out.paper = hex(body.backgroundColor) || hex(getComputedStyle(document.documentElement).backgroundColor);
  return out;
}

const args = process.argv.slice(2);
let shots = null;
if (args[0] === '--shots') { shots = path.resolve(args[1]); args.splice(0, 2); fs.mkdirSync(shots, { recursive: true }); }
const sets = [[root, 'reference'], [path.join(root, '..', 'fixtures'), 'reference/fixtures']];
const work = fs.mkdtempSync(path.join(os.tmpdir(), 'bareed-gate-'));

// Drive the browser over the DevTools protocol: no npm dependency, and the
// throwaway profile keeps it away from the user's own browser data.
const profile = path.join(work, 'profile');
spawn(browser, ['--headless=new', '--disable-gpu', '--no-first-run', '--disable-extensions',
  `--user-data-dir=${profile}`, '--remote-debugging-port=0', '--hide-scrollbars',
  '--force-device-scale-factor=1', '--proxy-server=127.0.0.1:9', 'about:blank'], { stdio: 'ignore', detached: true }).unref();
// On Windows the launcher exits and prints nothing; the browser writes its port here.
let port = 0;
for (let i = 0; i < 100 && !port; i++) {
  await new Promise((resolve) => setTimeout(resolve, 200));
  try { port = +fs.readFileSync(path.join(profile, 'DevToolsActivePort'), 'utf8').split('\n')[0]; } catch { /* not yet */ }
}
if (!port) throw new Error('browser did not start');
const target = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).find((t) => t.type === 'page');
const ws = new WebSocket(target.webSocketDebuggerUrl);
await new Promise((resolve) => ws.addEventListener('open', resolve));
let next = 0;
const waiting = new Map();
const events = [];
ws.addEventListener('message', (e) => {
  const msg = JSON.parse(e.data);
  if (msg.id && waiting.has(msg.id)) { waiting.get(msg.id)(msg); waiting.delete(msg.id); }
  else if (msg.method) events.splice(0).forEach((f) => f(msg) || events.push(f));
});
const send = (method, params = {}) => new Promise((resolve, reject) => {
  const id = ++next;
  waiting.set(id, (msg) => (msg.error ? reject(new Error(`${method}: ${msg.error.message}`)) : resolve(msg.result)));
  ws.send(JSON.stringify({ id, method, params }));
});
const event = (name) => new Promise((resolve) => events.push((msg) => msg.method === name && (resolve(msg.params), true)));
await send('Page.enable');
// The references describe the light rendering whatever the machine prefers.
await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'light' }] });
const metrics = (height) => send('Emulation.setDeviceMetricsOverride', { width: WIDTH, height, deviceScaleFactor: 1, mobile: false });

try {
  for (const [dir, target] of sets) {
    fs.mkdirSync(path.join(root, target), { recursive: true });
    for (const file of fs.readdirSync(dir).filter((f) => f.endsWith('.html')).sort()) {
      const name = file.slice(0, -5);
      if (args.length && !args.includes(name)) continue;
      // Bareed lays every message out in standards mode. A page without
      // a doctype would be captured with quirks-mode margins and line boxes.
      const raw = fs.readFileSync(path.join(dir, file), 'utf8');
      const html = /^\s*<!doctype/i.test(raw) ? raw : `<!DOCTYPE html>\n${raw}`;
      const page = path.join(work, `${name}.html`);
      // Fonts go last so no template rule can override them.
      fs.writeFileSync(page, /<\/body>/i.test(html) ? html.replace(/<\/body>/i, `${css}</body>`) : `${html}${css}`);
      await metrics(2000);
      const loaded = event('Page.loadEventFired');
      await send('Page.navigate', { url: pathToFileURL(page).href });
      await loaded;
      const result = await send('Runtime.evaluate', {
        expression: `document.fonts.ready.then(() => JSON.stringify((${probe})()))`, awaitPromise: true, returnByValue: true,
      });
      if (result.exceptionDetails) throw new Error(`${name}: ${result.exceptionDetails.text}`);
      const data = JSON.parse(result.result.value);
      if (data.width !== WIDTH) throw new Error(`${name}: viewport ${data.width}`);
      fs.writeFileSync(path.join(root, target, `${name}.json`), JSON.stringify(data, null, 1) + '\n');
      if (shots) {
        await metrics(Math.ceil(data.height));
        const shot = await send('Page.captureScreenshot', { format: 'png' });
        fs.writeFileSync(path.join(shots, `${name}.png`), Buffer.from(shot.data, 'base64'));
      }
      console.log(`${name}: ${data.images.length} images, ${data.texts.length} texts, ${data.paints.length} paints, ${data.height}px`);
    }
  }
} finally {
  await send('Browser.close').catch(() => {});
  ws.close();
  // The browser may still hold profile files for a moment after it closes.
  for (let i = 0; i < 20; i++) {
    await new Promise((resolve) => setTimeout(resolve, 500));
    try { fs.rmSync(work, { recursive: true, force: true }); break; } catch { /* retry */ }
  }
}
