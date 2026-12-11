import {
  $,
  $$,
  act,
  api,
  base,
  choices,
  click,
  close,
  dialog,
  esc,
  field,
  folders,
  input,
  notify,
  select,
  state,
  submit,
  trace,
} from "./ui.js";

const operators = [
  "wildcard",
  "contains",
  "equals",
  "starts with",
  "ends with",
];
const fields = [
  "subject",
  "sender",
  "to",
  "cc",
  "body",
  "category",
  "importance",
  "attachments",
];
const actions = ["mark read", "mark unread", "flag", "categorize", "move"];
const emptyCondition = () => ({ field: "subject", op: "wildcard", value: "" });
function condition(c) {
  return (
    '<div class="condition-row">' +
    select("field", fields, c.field) +
    select("op", operators, c.op) +
    input("value", c.value, "text", true) +
    '<button type="button" class="tool-btn remove" aria-label="Remove condition">×</button></div>'
  );
}
function actionRow(a) {
  return (
    '<div class="action-row">' +
    select("type", actions, a.type) +
    '<span class="argument">' +
    argument(a) +
    "</span>" +
    '<button type="button" class="tool-btn remove" aria-label="Remove action">×</button></div>'
  );
}
function argument(a) {
  if (a.type === "move")
    return select("value", folders(false), a.value);
  if (a.type === "categorize" && state.account.provider === "proton")
    return select(
      "value",
      state.account.folders
        .filter((f) => f.role === "label")
        .map((f) => [f.id, f.name]),
      a.value,
    );
  if (a.type === "categorize") return input("value", a.value, "text", true);
  return "";
}

export async function renderRules() {
  state.rules = await api(base() + "/rules");
  $("#rulesBadge").textContent = state.rules.length;
  $("#ruleMatchTag").textContent = state.rules.some((r) => r.enabled)
    ? "Rules active"
    : "Rules off";
  $("#rulesGrid").innerHTML =
    state.rules
      .map(
        (r, i) =>
          '<div class="rule-card"><div class="rule-card-top"><b class="rule-action">' +
          esc(r.name) +
          '</b><button class="rule-toggle ' +
          (r.enabled ? "on" : "") +
          '" data-toggle="' +
          i +
          '" aria-label="Toggle ' +
          esc(r.name) +
          '" aria-pressed="' +
          r.enabled +
          '"></button></div>' +
          '<div class="rule-condition">' +
          r.conditions
            .map(
              (c) =>
                esc(c.field) +
                " " +
                esc(c.op) +
                ' <span class="rule-pattern">' +
                esc(c.value) +
                "</span>",
            )
            .join(r.mode === "all" ? " and " : " or ") +
          "</div>" +
          '<p class="module-sub">' +
          r.actions
            .map(
              (a) =>
                esc(a.type) +
                (a.value
                  ? " " +
                    esc(
                      state.account.folders.find((f) => f.id === a.value)
                        ?.name || a.value,
                    )
                  : ""),
            )
            .join(", ") +
          "</p>" +
          '<div class="actions"><button class="tool-btn" data-edit="' +
          i +
          '">Edit</button><button class="tool-btn" data-up="' +
          i +
          '" ' +
          (!i ? "disabled" : "") +
          ">Move up</button></div></div>",
      )
      .join("") || "<p>No rules yet.</p>";
  $$("[data-toggle]").forEach((b) =>
    click('[data-toggle="' + b.dataset.toggle + '"]', async () => {
      const r = state.rules[+b.dataset.toggle];
      await api(base() + "/rules", { ...r, enabled: !r.enabled });
      await renderRules();
    }),
  );
  $$("[data-up]").forEach((b) =>
    click('[data-up="' + b.dataset.up + '"]', async () => {
      const i = +b.dataset.up,
        ids = state.rules.map((r) => r.id);
      [ids[i], ids[i - 1]] = [ids[i - 1], ids[i]];
      await api(base() + "/rules/order", { ids });
      await renderRules();
    }),
  );
  $$("[data-edit]").forEach((b) =>
    click('[data-edit="' + b.dataset.edit + '"]', () =>
      editRule(state.rules[+b.dataset.edit]),
    ),
  );
}

export function editRule(existing) {
  const r = existing || {
    name: "",
    enabled: true,
    stop: false,
    mode: "all",
    conditions: [emptyCondition()],
    exceptions: [],
    actions: [{ type: "mark read" }],
  };
  dialog(
    existing ? "Edit rule" : "New rule",
    '<form id="editRule">' +
      field("Rule name", input("name", r.name, "text", true)) +
      field(
        "Match",
        select(
          "mode",
          [
            ["all", "All conditions"],
            ["any", "Any condition"],
          ],
          r.mode,
        ),
      ) +
      '<h3>Conditions</h3><div id="conditions">' +
      r.conditions.map(condition).join("") +
      "</div>" +
      act("addCondition", "Add condition") +
      "<p>Wildcards match the whole field. Use * for any text and ? for one character. For attachments, use yes or no.</p>" +
      '<h3>Except when any of these match</h3><div id="exceptions">' +
      r.exceptions.map(condition).join("") +
      "</div>" +
      act("addException", "Add exception") +
      '<h3>Actions</h3><div id="actions">' +
      r.actions.map(actionRow).join("") +
      "</div>" +
      act("addAction", "Add action") +
      '<label class="check"><input type="checkbox" name="stop" ' +
      (r.stop ? "checked" : "") +
      "> Stop processing later rules</label>" +
      '<div class="actions"><button class="send-btn">Save rule</button>' +
      act("previewRule", "Test on a message") +
      (existing ? act("removeRule", "Delete rule") : "") +
      '</div><section id="ruleTest"></section></form>',
  );
  const f = $("#editRule");
  f.addEventListener("click", (e) => {
    if (e.target.matches(".remove")) e.target.parentElement.remove();
  });
  f.addEventListener("change", (e) => {
    if (e.target.name === "type")
      $(".argument", e.target.parentElement).innerHTML = argument({
        type: e.target.value,
      });
  });
  click("#addCondition", () =>
    $("#conditions").insertAdjacentHTML(
      "beforeend",
      condition(emptyCondition()),
    ),
  );
  click("#addException", () =>
    $("#exceptions").insertAdjacentHTML(
      "beforeend",
      condition(emptyCondition()),
    ),
  );
  click("#addAction", () =>
    $("#actions").insertAdjacentHTML("beforeend", actionRow({ type: "flag" })),
  );
  const rows = (id) =>
    $$("#" + id + " > div").map((row) =>
      Object.fromEntries($$("input,select", row).map((x) => [x.name, x.value])),
    );
  const read = () => ({
    ...r,
    name: f.elements.name.value,
    mode: f.elements.mode.value,
    stop: f.elements.stop.checked,
    conditions: rows("conditions"),
    exceptions: rows("exceptions"),
    actions: rows("actions"),
  });
  submit(f, async () => {
    await api(base() + "/rules", read());
    close();
    await renderRules();
    notify("Rule saved.");
  });
  click("#removeRule", async () => {
    if (confirm("Delete this rule?")) {
      await api(base() + "/rules/" + r.id, {}, "DELETE");
      close();
      await renderRules();
    }
  });
  click("#previewRule", async () => {
    if (!f.reportValidity()) return;
    const messages = state.mail;
    if (!messages.length) {
      notify("Select a folder with cached mail to test this rule.");
      return;
    }
    $("#ruleTest").innerHTML =
      field(
        "Test message",
        select(
          "testMessage",
          messages.map((m) => [m.id, m.subject]),
          state.current?.id,
        ),
      ) + '<div id="result"></div>';
    const test = async () => {
      $("#result").innerHTML = trace(
        await api(base() + "/rules/run", {
          message: f.elements.testMessage.value,
          draftRule: read(),
        }),
      );
    };
    f.elements.testMessage.onchange = () =>
      test().catch((e) => notify(e.message));
    await test();
  });
}

export async function activity() {
  const a = await api(base() + "/activity");
  dialog(
    "Rule and sync activity",
    "<h3>Waiting for the server</h3>" +
      (a.queue
        .map(
          (q) =>
            '<div class="simple-item"><div><b>' +
            esc(q.subject) +
            "</b><p>" +
            esc(q.type) +
            " · " +
            esc(q.error || q.state) +
            "</p></div>" +
            (q.error
              ? '<button class="tool-btn" data-retry="' +
                q.id +
                '">Retry</button>'
              : "") +
            (q.state === "review"
              ? '<button class="tool-btn" data-resolve="' +
                q.id +
                '">Use server copy</button>'
              : "") +
            "</div>",
        )
        .join("") || "<p>All local changes have synced.</p>") +
      "<h3>Recent rule runs</h3>" +
      (a.history
        .map(
          (h) =>
            "<details><summary>" +
            esc(h.subject) +
            " · " +
            esc(new Date(h.stamp * 1000).toLocaleString()) +
            "</summary>" +
            trace(h) +
            "</details>",
        )
        .join("") || "<p>No rule runs yet.</p>"),
  );
  $$("[data-retry]").forEach((b) =>
    click('[data-retry="' + b.dataset.retry + '"]', async () => {
      await api(base() + "/sync", { retry: b.dataset.retry });
      notify("Retry requested.");
      await activity();
    }),
  );
  $$("[data-resolve]").forEach((b) =>
    click('[data-resolve="' + b.dataset.resolve + '"]', async () => {
      if (
        confirm(
          "Replace this message’s pending local changes with its current server version?",
        )
      ) {
        await api(base() + "/activity/" + b.dataset.resolve + "/resolve", {});
        await activity();
      }
    }),
  );
}
export function setupRules() {
  $("#rulesView .module-header").insertAdjacentHTML(
    "beforeend",
    '<div class="actions">' +
      act("activity", "Activity") +
      act("runFolder", "Run on folder") +
      act("advanced", "New rule", true) +
      "</div>",
  );
  click("#runFolder", () => {
    dialog(
      "Run rules on cached mail",
      field("Folder", select("runTarget", folders(), state.folder)) +
        act("previewFolder", "Preview", true) +
        '<div id="folderPreview"></div>',
    );
    $("[name=runTarget]").onchange = () =>
      $("#folderPreview").replaceChildren();
    click("#previewFolder", async () => {
      const folder = $("[name=runTarget]").value,
        path = base() + "/rules/folder";
      const result = await api(path, { folder });
      $("#folderPreview").innerHTML =
        "<p>" +
        result.matched +
        " of " +
        result.checked +
        " cached messages match.</p>" +
        (result.matched ? act("applyFolder", "Apply rules", true) : "");
      click("#applyFolder", async () => {
        const done = await api(path, { folder, apply: true });
        close();
        notify("Applied rules to " + done.matched + " messages.");
      });
    });
  });
  $("#rulesView .module-sub").textContent =
    "Rules run locally in this order. Changes sync when the account is online.";
  $("#ruleActionSelect").innerHTML = choices(
    ["mark read", "mark unread", "flag"],
    "mark read",
  );
  click("#advanced", () => editRule());
  click("#activity", activity);
  submit($("#ruleForm"), async () => {
    const value = $("#rulePatternInput").value.trim(),
      type = $("#ruleActionSelect").value;
    await api(base() + "/rules", {
      name: type + " · " + value,
      enabled: true,
      stop: false,
      mode: "all",
      exceptions: [],
      conditions: [{ field: "subject", op: "wildcard", value }],
      actions: [{ type }],
    });
    $("#rulePatternInput").value = "";
    await renderRules();
    notify("Rule saved.");
  });
}
