import {
  $,
  $$,
  act,
  api,
  area,
  base,
  click,
  close,
  dialog,
  esc,
  field,
  input,
  select,
  notify,
  state,
  submit,
} from "./ui.js";

export async function drafts() {
  const data = await api(base() + "/items/drafts");
  dialog(
    "Local drafts",
    act("newDraft", "New message", true) +
      data.items
        .map(
          (d, i) =>
            '<div class="simple-item"><div><b>' +
            esc(d.subject || "(No subject)") +
            "</b><p>" +
            esc(
              d.delivery ||
                d.scheduleError ||
                (d.scheduledAt
                  ? "Scheduled locally · " +
                    new Date(d.scheduledAt).toLocaleString()
                  : d.to),
            ) +
            "</p></div>" +
            '<div class="actions"><button class="tool-btn" data-draft="' +
            i +
            '">Open</button>' +
            (d.scheduledAt && !d.delivery
              ? '<button class="tool-btn" data-cancel="' +
                i +
                '">Cancel schedule</button>'
              : "") +
            '<button class="tool-btn" data-discard="' +
            i +
            '">Discard</button></div></div>',
        )
        .join(""),
  );
  click("#newDraft", () => compose());
  for (const b of $$("[data-cancel]"))
    click('[data-cancel="' + b.dataset.cancel + '"]', async () => {
      await api(
        base() + "/drafts/" + data.items[+b.dataset.cancel].id + "/unschedule",
        {},
      );
      await drafts();
    });
  for (const b of $$("[data-draft]"))
    click('[data-draft="' + b.dataset.draft + '"]', () =>
      compose(data.items[+b.dataset.draft]),
    );
  for (const b of $$("[data-discard]"))
    click('[data-discard="' + b.dataset.discard + '"]', async () => {
      if (confirm("Discard this local draft?")) {
        await api(
          base() + "/items/drafts/" + data.items[+b.dataset.discard].id,
          {},
          "DELETE",
        );
        await drafts();
      }
    });
}
async function attachment(f) {
  return new Promise((resolve, reject) => {
    const r = new FileReader();
    r.onerror = () => reject(new Error("Unable to read attachment."));
    r.onload = () =>
      resolve({
        name: f.name,
        contentType: f.type || "application/octet-stream",
        contentBytes: r.result.split(",")[1],
      });
    r.readAsDataURL(f);
  });
}
export function compose(d = {}) {
  const a = state.account;
  const locked = !!(d.delivery || d.scheduledAt);
  const protection =
    a.provider === "proton"
      ? '<aside class="rule-builder"><b>Proton Mail Bridge</b>' +
        "<p>Mail between Proton accounts is end-to-end encrypted. External recipients receive standard mail unless you configured their PGP keys in Proton Contacts.</p>" +
        '<a href="https://mail.proton.me/" target="_blank" rel="noreferrer">Start a password-protected message in Proton Mail ↗</a><p>This opens a separate composer.</p></aside>'
      : "";
  dialog(
    locked ? (d.delivery ? "Delivery status" : "Scheduled message") : "New message",
    '<form id="composeForm"><p>From ' +
      esc(a.email) +
      "</p>" +
      protection +
      field("To", input("to", d.to)) +
      "<details " +
      (d.cc || d.bcc ? "open" : "") +
      "><summary>Cc and Bcc</summary>" +
      field("Cc", input("cc", d.cc)) +
      field("Bcc", input("bcc", d.bcc)) +
      "</details>" +
      field("Subject", input("subject", d.subject)) +
      '<label class="check"><input type="checkbox" id="richMode"> Rich text</label>' +
      '<div id="plainField">' +
      field("Message", area("body", d.body, 8)) +
      "</div>" +
      '<div id="richField" hidden><div class="actions" id="formatTools">' +
      act("bold", "Bold") +
      act("italic", "Italic") +
      act("underline", "Underline") +
      act("insertUnorderedList", "Bullet list") +
      "</div>" +
      '<div id="richBody" role="textbox" aria-label="Formatted message" aria-multiline="true" contenteditable="true"></div></div>' +
      field(
        "Attachments · 2.5 MB total",
        '<input type="file" name="files" multiple>',
      ) +
      "<p>" +
      esc((d.attachments || []).map((a) => a.name).join(", ")) +
      "</p>" +
      (locked
        ? "<p>" +
          esc(
            d.delivery ||
              "Scheduled locally · " + new Date(d.scheduledAt).toLocaleString(),
          ) +
          "</p>"
        : field(
            "Delivery",
            select(
              "deliveryMode",
              [
                ["now", "Send now"],
                ["local", "Schedule on this computer"],
                ...(a.provider === "sample"
                  ? []
                  : [["server", "Schedule on mail server"]]),
              ],
              "now",
            ),
          ) +
          '<div id="scheduleTime" hidden>' +
          field("Send at (local time)", input("when", "", "datetime-local")) +
          '<p id="scheduleHint"></p></div>' +
          '<div class="actions"><button class="send-btn" value="send">' +
          (a.provider === "sample" ? "Send to sample mailbox" : "Send") +
          '</button><button class="tool-btn" value="save">Save draft</button></div>') +
      "</form>",
  );
  const editor = $("#richBody"),
    plain = $("[name=body]");
  const timing = $("[name=deliveryMode]");
  if (timing)
    timing.onchange = () => {
      $("#scheduleTime").hidden = timing.value === "now";
      $("#scheduleHint").textContent =
        timing.value === "server"
          ? "The provider handles delivery after accepting the request."
          : "Keep Bareed running. Overdue mail sends when Bareed is online again.";
      $("#composeForm [value=send]").textContent =
        timing.value === "now" ? "Send" : "Schedule send";
    };
  const mode = () => {
    const rich = $("#richMode").checked;
    if (rich) editor.textContent = plain.value;
    else plain.value = editor.innerText;
    $("#richField").hidden = !rich;
    $("#plainField").hidden = rich;
  };
  if (d.html) {
    $("#richMode").checked = true;
    mode();
    editor.innerHTML = d.html;
  }
  if (locked) {
    for (const field of $$("#composeForm input, #composeForm textarea")) {
      if (field.type === "text" || field.tagName === "TEXTAREA")
        field.readOnly = true;
      else field.disabled = true;
    }
    editor.contentEditable = "false";
    $("#formatTools").hidden = true;
    $("#composeForm").onsubmit = (event) => event.preventDefault();
    return;
  }
  $("#richMode").onchange = mode;
  $("#formatTools").onmousedown = (e) => e.preventDefault();
  for (const b of $$("#formatTools button"))
    b.onclick = () => {
      editor.focus();
      document.execCommand(b.id);
    };
  editor.onpaste = (e) => {
    e.preventDefault();
    document.execCommand(
      "insertText",
      false,
      e.clipboardData.getData("text/plain"),
    );
  };
  editor.ondrop = (e) => e.preventDefault();
  let sending = false;
  submit($("#composeForm"), async (data, btn) => {
    if (sending) return;
    sending = true;
    try {
      let schedule = {};
      if (btn.value === "send" && data.deliveryMode !== "now") {
        const when = new Date(data.when);
        if (!(when.getTime() > Date.now()))
          throw new Error("Select a future delivery time.");
        schedule = { when: when.toISOString(), mode: data.deliveryMode };
      }
      const files = [...$("#composeForm [name=files]").files];
      const bytes =
        (d.attachments || []).reduce(
          (n, a) => n + a.contentBytes.length * 0.75,
          0,
        ) + files.reduce((n, f) => n + f.size, 0);
      if (bytes > 2500000)
        throw new Error("Attachments must total 2.5 MB or less.");
      const list = [
        ...(d.attachments || []),
        ...(await Promise.all(files.map(attachment))),
      ];
      delete data.files;
      if ($("#richMode").checked) {
        data.html = editor.innerHTML;
        data.body = editor.innerText;
      }
      const saved = await api(base() + "/items/drafts", {
        ...data,
        attachments: list,
        id: d.id,
        replySource: d.replySource,
        replyMethod: d.replyMethod,
      });
      d.id = saved.id;
      if (btn.value === "send") {
        await api(base() + "/send/" + saved.id, schedule);
        notify(
          schedule.when
            ? "Scheduled for " + new Date(schedule.when).toLocaleString()
            : a.provider === "sample"
              ? "Message added to sample Sent."
              : "Message accepted for sending.",
        );
      } else notify("Draft saved on this computer.");
      close();
    } finally {
      sending = false;
    }
  });
}
