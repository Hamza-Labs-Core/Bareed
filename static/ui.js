export const $ = (selector, root = document) => root.querySelector(selector);
export const $$ = (selector, root = document) => [
  ...root.querySelectorAll(selector),
];
export const esc = (value) =>
  String(value ?? "").replace(
    /[&<>"']/g,
    (c) =>
      ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[
        c
      ],
  );
export const state = {
  accounts: [],
  account: null,
  folder: "",
  mail: [],
  current: null,
  rules: [],
  view: "mail",
};
export const base = () => "/api/" + encodeURIComponent(state.account.id);
export const choices = (items, selected) =>
  items
    .map((item) => {
      const [id, name] = Array.isArray(item) ? item : [item, item];
      return (
        '<option value="' +
        esc(id) +
        '" ' +
        (id === selected ? "selected" : "") +
        ">" +
        esc(name) +
        "</option>"
      );
    })
    .join("");
export const folders = (includeLabels = true) => state.account.folders
  .filter((f) => includeLabels || f.role !== "label")
  .map((f) => [f.id, f.name]);
export const act = (id, label, primary = false) =>
  '<button type="button" id="' +
  id +
  '" class="' +
  (primary ? "send-btn" : "tool-btn") +
  '">' +
  esc(label) +
  "</button>";
export const field = (label, control) =>
  '<label class="field"><span>' + esc(label) + "</span>" + control + "</label>";
export const input = (name, value = "", type = "text", required = false) =>
  '<input name="' +
  name +
  '" type="' +
  type +
  '" value="' +
  esc(value) +
  '" ' +
  (required ? "required" : "") +
  ">";
export const select = (name, opts, value) =>
  '<select name="' + name + '">' + choices(opts, value) + "</select>";
export const area = (name, value = "", rows = 5) =>
  '<textarea name="' +
  name +
  '" rows="' +
  rows +
  '">' +
  esc(value) +
  "</textarea>";
export function notify(message) {
  const box = $("#notice");
  box.textContent = message;
  box.hidden = false;
  if (box.showPopover) {
    box.setAttribute("popover", "manual");
    box.showPopover();
  }
  clearTimeout(notify.timer);
  notify.timer = setTimeout(() => {
    if (box.hidePopover) box.hidePopover();
    box.hidden = true;
  }, 6500);
}
export const guard = (fn) => async (event) => {
  try {
    await fn(event);
  } catch (e) {
    notify(e.message);
  }
};
export function click(selector, fn, root = document) {
  const el = $(selector, root);
  if (el) el.onclick = guard(fn);
}
export async function api(path, data, method) {
  const opts = { method: method || (data === undefined ? "GET" : "POST") };
  if (opts.method !== "GET") {
    opts.headers = {
      "Content-Type": "application/json",
      "X-Bareed": $("meta[name=bareed-token]").content,
    };
    opts.body = JSON.stringify(data ?? {});
  }
  const response = await fetch(path, opts);
  const result = await response.json();
  if (!response.ok) throw new Error(result.error || "Request failed.");
  return result;
}
export function dialog(title, html) {
  const d = $("#dialog");
  d.innerHTML =
    '<div class="dialog-head"><h2>' +
    esc(title) +
    "</h2>" +
    act("closeDialog", "Close") +
    "</div>" +
    html;
  click("#closeDialog", () => d.close());
  if (!d.open) d.showModal();
  return d;
}
export const close = () => $("#dialog").close();
export function submit(form, handler) {
  form.onsubmit = guard(async (e) => {
    e.preventDefault();
    const btn = e.submitter;
    if (btn) btn.disabled = true;
    try {
      await handler(Object.fromEntries(new FormData(form)), btn);
    } finally {
      if (btn) btn.disabled = false;
    }
  });
}
export const addr = (r) => r?.emailAddress?.address || "";
export const sender = (m) =>
  m?.from?.emailAddress?.name || addr(m?.from) || "Unknown sender";
export const initials = (name) =>
  name
    .split(/\s+/)
    .slice(0, 2)
    .map((n) => Array.from(n)[0])
    .join("")
    .toUpperCase();
export function trace(result) {
  return (
    result.trace
      .map(
        (r) =>
          '<div class="simple-item"><div><b>' +
          esc(r.rule) +
          "</b> · " +
          esc(r.reason) +
          '<div class="simple-item-sub">' +
          r.tests
            .map(
              (t) =>
                (t.exception ? "Except " : "") +
                esc(t.field) +
                " " +
                esc(t.op) +
                " " +
                esc(t.value) +
                " " +
                (t.matched ? "✓" : "×"),
            )
            .join(" · ") +
          "</div></div></div>",
      )
      .join("") +
    "<p>Actions: " +
    (result.actions
      .map(
        (a) =>
          esc(a.type) +
          (a.value
            ? " " +
              esc(
                state.account.folders.find((f) => f.id === a.value)?.name ||
                  a.value,
              )
            : ""),
      )
      .join(", ") || "None") +
    "</p>"
  );
}
