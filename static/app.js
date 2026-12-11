import {
  $,
  $$,
  act,
  addr,
  api,
  base,
  choices,
  click,
  close,
  dialog,
  esc,
  field,
  folders,
  guard,
  initials,
  notify,
  select,
  sender,
  state,
  trace,
} from "./ui.js";
import { accounts } from "./accounts.js";
import { activity, renderRules, setupRules } from "./rules.js";
import { editItem, showItems } from "./organizer.js";
import { compose, drafts } from "./compose.js";

let sequence = 0,
  reading = 0,
  more = false;
const role = (name) => state.account.folders.find((f) => f.role === name)?.id;
const bodyText = (m) => m?.body?.content || "";
const isSampleBrand = (m) =>
  state.account.id === "sample" && sender(m) === "Mailchimp";
const date = (value) =>
  value
    ? new Date(value).toLocaleDateString([], { month: "short", day: "numeric" })
    : "";
const avatars = (m) =>
  '<div class="avatar ' +
  (isSampleBrand(m) ? "mc" : "") +
  '">' +
  esc(initials(sender(m))) +
  (!m.isRead ? '<span class="unread-dot" aria-label="Unread"></span>' : "") +
  "</div>";

function footer() {
  const a = state.account;
  $(".pane-footer > span").textContent = a.email;
  $(".pane-footer-right").textContent =
    a.provider === "sample"
      ? "Local sample mailbox"
      : (a.paused ? "Offline" : a.status) + " · " + a.pending + " pending";
  $(".rail-status").title = $(".pane-footer-right").textContent;
}
async function switchAccount(id) {
  ++sequence;
  ++reading;
  const all = await api("/api/accounts");
  state.accounts = all;
  state.account = all.find((a) => a.id === id) || all[0];
  state.folder = role("inbox") || state.account.folders[0]?.id || "";
  state.current = null;
  state.mail = [];
  localStorage.setItem("bareed.account", state.account.id);
  $("#accountName").textContent = state.account.email;
  $("#searchInput").value = "";
  $("#folder").innerHTML = choices(folders(), state.folder);
  for (const b of $$(".app-tab .badge:not(#rulesBadge):not(#unreadBadge)"))
    b.textContent = "";
  footer();
  await renderRules();
  await go("mail", state.account.id === "sample" ? "3" : null);
}
async function go(view, preferred = null) {
  state.view = view;
  for (const el of $$("[data-module]"))
    el.classList.toggle("active", el.dataset.module === view);
  $("#listPane").style.display = view === "mail" ? "flex" : "none";
  $("#mailPane").style.display = view === "mail" ? "flex" : "none";
  for (const el of $$(".module-view"))
    el.classList.toggle("active", el.id === view + "View");
  if (view === "mail") await refresh(preferred);
  else if (view === "rules") await renderRules();
  else await showItems(view);
}
function renderList() {
  $("#unreadBadge").textContent = state.mail.filter((m) => !m.isRead).length;
  $("#messageList").innerHTML =
    state.mail
      .map(
        (m, i) =>
          '<div tabindex="0" role="option" aria-selected="' +
          (m.id === state.current?.id) +
          '" class="msg-row ' +
          (m.id === state.current?.id ? "selected" : "") +
          '" data-row="' +
          i +
          '">' +
          avatars(m) +
          '<div class="msg-meta"><div class="msg-top"><span class="msg-sender">' +
          esc(sender(m)) +
          '</span><span class="msg-time">' +
          esc(date(m.receivedDateTime)) +
          '</span></div><div class="msg-subject">' +
          esc(m.subject || "(No subject)") +
          "</div>" +
          (m.categories || [])
            .map((c) => '<span class="msg-rule-chip">' + esc(c) + "</span>")
            .join("") +
          "</div></div>",
      )
      .join("") || '<p class="empty">No matching messages.</p>';
  if (more) {
    $("#messageList").insertAdjacentHTML(
      "beforeend",
      act("moreMail", "Load more messages"),
    );
    click("#moreMail", () => refresh(null, true));
  }
}
async function refresh(preferred = null, append = false) {
  const ticket = ++sequence;
  const messages = await api(
    base() +
      "/mail?" +
      new URLSearchParams({
        folder: state.folder,
        q: $("#searchInput").value,
        everywhere: $("#searchAll").checked ? "1" : "0",
        offset: append ? state.mail.length : 0,
      }),
  );
  if (ticket !== sequence) return;
  more = messages.length === 100;
  state.mail = append
    ? [...new Map([...state.mail, ...messages].map((m) => [m.id, m])).values()]
    : messages;
  const prev = preferred || state.current?.id;
  await read((state.mail.find((m) => m.id === prev) || state.mail[0])?.id);
}
async function read(id) {
  const ticket = ++reading,
    m = id ? await api(base() + "/mail/" + id) : null;
  if (ticket !== reading) return;
  state.current = m;
  renderList();
  const pane = $("#readingContent");
  for (const sel of ["#deleteBtn", "#markReadBtn", "#prevBtn", "#nextBtn"])
    $(sel).disabled = !m;
  if (!m) {
    pane.innerHTML = '<p class="empty">Select a message to read it.</p>';
    return;
  }
  $("#markReadBtn").textContent = m.isRead ? "Mark unread" : "Mark as read";
  const sample = m.sampleBody;
  const body = sample
    ? sample.body.map((p) => "<p>" + esc(p) + "</p>").join("") +
      (sample.steps
        ? '<ul class="step-list">' +
          sample.steps
            .map(
              (p) =>
                '<li class="step-item"><span class="step-pill"></span>' +
                esc(p) +
                "</li>",
            )
            .join("") +
          "</ul>"
        : "") +
      (sample.closing || []).map((p) => "<p>" + esc(p) + "</p>").join("")
    : '<p class="mail-body">' + esc(bodyText(m)) + "</p>";
  pane.innerHTML =
    '<div class="msg-date-label">' +
    esc(date(m.receivedDateTime)) +
    '</div><div class="sender-header"><div class="sender-info">' +
    '<div class="avatar ' +
    (isSampleBrand(m) ? "mc" : "") +
    '">' +
    esc(initials(sender(m))) +
    '</div><div><div class="sender-name">' +
    esc(sender(m)) +
    '</div><div class="sender-sub">' +
    esc(addr(m.from)) +
    " · To " +
    esc((m.toRecipients || []).map(addr).join(", ")) +
    "</div></div></div>" +
    '<button class="heart-btn ' +
    (m.flagged ? "liked" : "") +
    '" id="heartBtn" title="Toggle flag" aria-label="Toggle flag">' +
    (m.flagged ? "♥" : "♡") +
    '</button></div><h2 class="reading-subject">' +
    esc(m.subject || "(No subject)") +
    '</h2><div class="reading-body">' +
    body +
    "</div>" +
    '<div class="actions message-actions">' +
    act("reply", "Reply") +
    act("replyAll", "Reply all") +
    act("forward", "Forward") +
    act("move", "Move") +
    act("thread", "Conversation") +
    act("test", "Test rules") +
    (m.hasAttachments ? act("files", "Attachments") : "") +
    (m.html || state.account.provider === "outlook"
      ? act("formatted", "Formatted view")
      : "") +
    "</div>";
  click("#formatted", async () => {
    const { html } = await api(base() + "/mail/" + m.id + "/formatted");
    dialog(
      m.subject || "Formatted message",
      '<article class="formatted-mail">' +
        (html || esc(bodyText(m))) +
        "</article>",
    );
  });
  click("#thread", async () => {
    const messages = await api(base() + "/mail/" + m.id + "/conversation");
    dialog(
      "Conversation",
      messages
        .map(
          (row, i) =>
            '<div class="simple-item"><div><b>' +
            esc(row.subject) +
            "</b><p>" +
            esc(sender(row)) +
            " · " +
            esc(date(row.receivedDateTime)) +
            " · " +
            esc(
              state.account.folders.find((f) => f.id === row.folder)?.name ||
                row.folder,
            ) +
            '</p></div><button class="tool-btn" data-thread="' +
            i +
            '">Read</button></div>',
        )
        .join(""),
    );
    for (const b of $$("[data-thread]"))
      click('[data-thread="' + b.dataset.thread + '"]', async () => {
        const next = messages[+b.dataset.thread];
        state.folder = next.folder;
        $("#folder").value = next.folder;
        $("#searchInput").value = "";
        close();
        await refresh(next.id);
        if (state.current?.id !== next.id) await read(next.id);
      });
  });
  click("#heartBtn", () => change({ type: m.flagged ? "unflag" : "flag" }));
  click("#reply", () => reply(m));
  click("#replyAll", () => reply(m, true));
  click("#forward", async () => {
    const attachments = m.hasAttachments
      ? await api(base() + "/mail/" + m.id + "/attachments")
      : [];
    compose({
      subject: "Fwd: " + m.subject,
      body: "\n\n" + bodyText(m),
      attachments,
    });
  });
  click("#move", () => {
    dialog(
      "Move message",
      field("Destination", select("dest", folders(false), m.folder)) +
        act("confirmMove", "Move", true),
    );
    click("#confirmMove", async () => {
      await change({ type: "move", value: $("[name=dest]").value });
      close();
    });
  });
  click("#test", async () => {
    const result = await api(base() + "/rules/run", { message: m.id });
    dialog(
      "Rule preview",
      "<p>" +
        esc(m.subject) +
        "</p>" +
        trace(result) +
        act("runNow", "Apply matching rules", true),
    );
    click("#runNow", async () => {
      await api(base() + "/rules/run", { message: m.id, apply: true });
      close();
      await refresh();
      notify("Rules applied locally.");
    });
  });
  click("#files", async () => {
    const files = await api(base() + "/mail/" + m.id + "/attachments");
    dialog(
      "Attachments",
      files
        .map(
          (f, i) =>
            '<div class="simple-item">' +
            esc(f.name) +
            '<button class="tool-btn" data-file="' +
            i +
            '">Save</button></div>',
        )
        .join("") || "<p>No downloadable file attachments.</p>",
    );
    for (const b of $$("[data-file]"))
      click('[data-file="' + b.dataset.file + '"]', () => {
        const f = files[+b.dataset.file],
          bytes = Uint8Array.from(atob(f.contentBytes), (c) => c.charCodeAt(0));
        const url = URL.createObjectURL(
            new Blob([bytes], { type: "application/octet-stream" }),
          ),
          a = document.createElement("a");
        a.href = url;
        a.download = f.name;
        a.click();
        setTimeout(() => URL.revokeObjectURL(url), 60000);
      });
  });
}
function reply(m, all = false) {
  const to = (m.replyTo?.length ? m.replyTo : [m.from])
    .map(addr)
    .filter(Boolean);
  const skip = new Set(
    [state.account.email, ...to].map((a) => a.toLowerCase()),
  );
  const rest = [...(m.toRecipients || []), ...(m.ccRecipients || [])]
    .map(addr)
    .filter((a) => a && !skip.has(a.toLowerCase()));
  compose({
    to: to.join(", "),
    cc: all ? [...new Set(rest)].join(", ") : "",
    replySource: m.id,
    replyMethod: all ? "replyAll" : "reply",
    subject: /^re:/i.test(m.subject) ? m.subject : "Re: " + m.subject,
    body:
      "\n\nOn " +
      date(m.receivedDateTime) +
      ", " +
      sender(m) +
      " wrote:\n" +
      bodyText(m),
  });
}
async function change(action) {
  if (!state.current) return;
  await api(base() + "/mail/" + state.current.id + "/action", action);
  await refresh();
}
async function openAccounts() {
  await accounts(switchAccount);
}
setupRules();
for (const b of $$("[data-module]"))
  b.onclick = guard(() => go(b.dataset.module));
for (const b of $$("[data-add]"))
  b.onclick = guard(() => editItem(b.dataset.add));
click("#brandHome", (e) => {
  e.preventDefault();
  return go("mail");
});
click("#openRulesQuick", () => go("rules"));
click("#accountBtn", openAccounts);
click(".rail-btn[title=Account]", openAccounts);
click("#composeBtn", () => compose());
$("#composeBtn").insertAdjacentHTML("beforebegin", act("drafts", "Drafts"));
click("#drafts", drafts);
click("#markReadBtn", () =>
  change({ type: state.current?.isRead ? "mark unread" : "mark read" }),
);
click("#deleteBtn", () => {
  const dest = role("trash");
  if (!dest) throw new Error("Choose your trash folder using Move.");
  return change({ type: "move", value: dest });
});
function step(n) {
  const pos = state.mail.findIndex((m) => m.id === state.current?.id);
  const m = state.mail[pos + n];
  if (m) return read(m.id);
}
click("#prevBtn", () => step(-1));
click("#nextBtn", () => step(1));
click("#focusToggleTop", () => {
  const on = $("#focusSwitchTop").classList.toggle("on");
  document.body.classList.toggle("focus", on);
});
function selectRow(e) {
  const row = e.target.closest("[data-row]");
  if (row) {
    document.body.classList.add("reading");
    return read(state.mail[+row.dataset.row].id);
  }
}
click("#messageList", selectRow);
$("#messageList").onkeydown = guard((e) => {
  if (e.key === "Enter") return selectRow(e);
});
$("#mailPane .toolbar-left").insertAdjacentHTML(
  "afterbegin",
  act("back", "Inbox"),
);
click("#back", () => document.body.classList.remove("reading", "focus"));
$("#folder").onchange = guard(async (e) => {
  state.folder = e.target.value;
  state.current = null;
  await refresh();
});
let debounce;
$(".search-wrap").insertAdjacentHTML(
  "afterend",
  '<label id="scopeSearch" class="check" hidden><input type="checkbox" id="searchAll"> Search all folders</label>',
);
$("#searchAll").onchange = guard(() => refresh());
$("#searchInput").oninput = () => {
  $("#scopeSearch").hidden = !$("#searchInput").value;
  clearTimeout(debounce);
  debounce = setTimeout(() => refresh().catch((e) => notify(e.message)), 150);
};
await switchAccount(
  new URLSearchParams(location.search).get("account") ||
    localStorage.getItem("bareed.account"),
);
setInterval(async () => {
  if (
    document.hidden ||
    $("#dialog").open ||
    state.account.provider === "sample"
  )
    return;
  try {
    const id = state.account.id,
      all = await api("/api/accounts");
    if (id !== state.account.id) return;
    state.account = all.find((a) => a.id === id);
    footer();
    state.folder = state.account.folders.some((f) => f.id === state.folder)
      ? state.folder
      : role("inbox") || "";
    $("#folder").innerHTML = choices(folders(), state.folder);
    if (state.view === "mail" && state.mail.length <= 100) await refresh();
  } catch (e) {
    notify(e.message);
  }
}, 20000);
