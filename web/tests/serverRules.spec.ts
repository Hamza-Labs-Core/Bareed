import { expect, type Locator, type Page, type Request } from "@playwright/test";
import type { Rule } from "../src/rules";
import { held, login, outlook, test } from "./outlook";

const folderRoot = "https://graph.microsoft.com/v1.0/me/mailFolders/";
const folderRequest = (id: string) => (url: URL) =>
  url.origin + url.pathname === folderRoot + id;
const endpoint = folderRoot + "inbox/messageRules";
const read = "MailboxSettings.Read";
const manage = "MailboxSettings.ReadWrite";
const button = (page: Page, name: string) => page.getByRole("button", { name, exact: true });
const dialog = (page: Page) => page.getByRole("dialog");
// Read the rendered positions, since different text can look identical.
const visualOrder = (label: Locator) => label.evaluate((el) => {
  const node = el.firstChild as Text;
  return [...node.data.matchAll(/\p{L}+|\p{N}+|[()[\]]/gu)]
    .map(({ 0: part, index }) => {
      const range = document.createRange();
      range.setStart(node, index);
      range.setEnd(node, index + part.length);
      return { part, left: range.getBoundingClientRect().left };
    })
    .sort((a, b) => a.left - b.left)
    .map(({ part }) => part)
    .join(" ");
});
const row = (page: Page, name: string) =>
  dialog(page).getByRole("listitem").filter({ hasText: name });
const click = (page: Page, name: string) => button(page, name).click();
const action = (page: Page, name: string, label: string) =>
  row(page, name).getByRole("button", { name: label, exact: true }).click();
const rule = (n: number, displayName: string, extra: Partial<Rule> = {}): Rule => ({
  id: "rule+" + n + "=", sequence: n, displayName, isEnabled: true,
  isReadOnly: false, hasError: false, conditions: { subjectContains: ["Travel"] },
  actions: { markAsRead: true, stopProcessingRules: true }, ...extra,
});

async function setup(page: Page) {
  const mail = await outlook(page);
  const state = {
    mail, calls: [] as Request[], writes: [] as Request[],
    rules: [
      rule(1, "Tickets", { conditions: {
        subjectContains: ["Travel"],
        fromAddresses: [{ emailAddress: { name: "Airline", address: "info@example.test" } }],
      } }),
      rule(2, "Receipts", { isEnabled: false }),
      rule(3, "Locked", { isReadOnly: true }),
      rule(4, "Broken", { hasError: true }),
      rule(5, "Complex", { exceptions: { hasAttachments: true },
        actions: { forwardTo: [{ emailAddress: { address: "other@example.test" } }] } }),
      rule(6, "Mystery", { conditions: { futureCondition: false } }),
      rule(7, "Unresolved", { actions: { moveToFolder: "not-found" } }),
      rule(8, "Unsafe", { actions: { moveToFolder: "f-deleteditems" } }),
      rule(9, "Many", { conditions: { subjectContains: ["A", "B"] } }),
      rule(10, "Remove spam", { actions: { delete: true } }),
    ],
    status: 200, writeStatus: 200, live: {} as Partial<Rule>,
    next: "", lose: false, stale: false, failRefresh: false,
    duplicatePriority: false, returnedAddress: "",
  };
  await page.context().route((url) => url.href === endpoint ||
    url.href.startsWith(endpoint + "?") || url.href.startsWith(endpoint + "/"), async (route) => {
    const req = route.request();
    const url = new URL(req.url());
    const method = req.method();
    const headers = { "access-control-allow-origin": "*" };
    const json = (data: unknown, status = 200) => route.fulfill({ json: data, status, headers });
    expect(req.headers().authorization).toBe("Bearer " + (method === "GET" ? read : manage) + "-alex");
    expect(req.headers().prefer).toContain('IdType="ImmutableId"');
    state.calls.push(req);
    const id = decodeURIComponent(url.pathname.slice(new URL(endpoint).pathname.length + 1));
    const current = state.rules.find((r) => r.id === id);
    if (method === "GET") {
      if (state.status !== 200) return json({ error: { message: "private diagnostic" } }, state.status);
      if (id) return current ? json({ "@odata.context": "entity", ...current, ...state.live }) : json({}, 404);
      if (url.searchParams.has("$skiptoken")) return json({ value: state.rules.slice(0, 2) });
      return json({
        value: state.rules.slice(2),
        "@odata.nextLink": state.next || endpoint + "?$skiptoken=page%2B2",
      });
    }
    state.writes.push(req);
    if (state.failRefresh) state.status = 500;
    if (state.lose) return route.abort();
    if (state.writeStatus !== 200) return json({}, state.writeStatus);
    const patch = method === "DELETE" ? null : req.postDataJSON();
    if (state.returnedAddress && patch?.conditions?.fromAddresses)
      patch.conditions.fromAddresses[0].emailAddress.address = state.returnedAddress;
    if (method === "POST") {
      const saved = rule(11, "New", patch);
      state.rules.push(saved);
      return json(saved, 201);
    }
    if (!current) return json({}, 404);
    if (method === "DELETE") {
      state.rules = state.rules.filter((r) => r !== current);
      return route.fulfill({ status: 204, headers });
    }
    expect(method).toBe("PATCH");
    if (!state.stale) {
      if (patch.sequence && !state.duplicatePriority) {
        const other = state.rules.find((r) => r.sequence === patch.sequence)!;
        other.sequence = current.sequence;
      }
      Object.assign(current, patch);
    }
    return json({ ...current, ...patch });
  });
  await login(page);
  await expect(button(page, "Projects")).toBeVisible();
  return state;
}

async function open(page: Page) {
  await click(page, "Outlook Inbox rules");
  await click(page, "Allow reading rules");
  await expect(row(page, "Tickets")).toBeVisible({ timeout: 12000 });
}
async function unlock(page: Page) {
  await open(page);
  await click(page, "Allow managing rules");
  await expect(button(page, "Create rule")).toBeVisible({ timeout: 12000 });
}
async function confirmChange(page: Page, outcome = "Change verified in Outlook.") {
  await click(page, "Confirm in Outlook");
  await expect(dialog(page).getByRole("status")).toContainText(outcome);
}

test("isolated opt-ins, full order, locked rules and safe folder choices", async ({ page }) => {
  const state = await setup(page);
  expect(state.mail.auth.get("scope")).not.toContain("MailboxSettings");
  await click(page, "Outlook Inbox rules");
  expect(state.mail.prompts).toHaveLength(1);
  expect(state.calls).toHaveLength(0);
  await click(page, "Allow reading rules");
  await expect(dialog(page).getByRole("listitem")).toHaveCount(10);
  expect(state.mail.auth.get("scope")?.split(" ")).toContain(read);
  expect(state.mail.auth.get("scope")).not.toContain(manage);
  expect(state.calls).toHaveLength(2);
  await expect(dialog(page).getByRole("listitem").first()).toContainText("Tickets");
  await expect(row(page, "Tickets")).toContainText("Stop processing");
  await expect(row(page, "Complex")).toContainText("Has attachments");
  await expect(row(page, "Complex")).toContainText("other@example.test");
  await expect(row(page, "Unresolved")).toContainText("Unresolved folder");
  await expect(button(page, "Edit")).toHaveCount(0);
  await click(page, "Allow managing rules");
  await expect(button(page, "Edit")).toHaveCount(2);
  expect(state.mail.auth.get("scope")?.split(" ")).toContain(manage);
  for (const name of ["Locked", "Broken", "Complex", "Mystery", "Unresolved", "Unsafe", "Many", "Remove spam"])
    await expect(row(page, name).getByRole("button")).toHaveCount(0);
  await expect(row(page, "Receipts").getByRole("button", { name: "Move later" })).toBeDisabled();
  await click(page, "Create rule");
  await expect(dialog(page).locator("option")).toHaveText(["Don’t move", "archive", "Projects"]);
  await expect(button(page, "Review change")).toBeDisabled();
  await click(page, "Cancel");
  await action(page, "Tickets", "Disable");
  await click(page, "Cancel");
  expect(state.writes).toHaveLength(0);
});

test("cancelled, denied, wrong-account or insufficient grants preserve the mailbox and draft", async ({ page }) => {
  const state = await setup(page);
  await click(page, "New message");
  await page.getByLabel("Message body").fill("Unsaved local note");
  await click(page, "Close");
  await click(page, "Outlook Inbox rules");
  await click(page, "Close rules");
  expect(state.mail.prompts).toHaveLength(1);
  for (const mode of ["deny", "account", "scope"]) {
    state.mail.deny = mode === "deny";
    state.mail.account = mode === "account" ? "bea" : "alex";
    state.mail.settingsGrant = mode === "scope" ? "Mail.Read" : undefined;
    await click(page, "Outlook Inbox rules");
    await click(page, "Allow reading rules");
    await expect(dialog(page).getByRole("status")).toContainText("wasn’t granted");
    await click(page, "Close rules");
  }
  expect(state.calls).toHaveLength(0);
  await expectNoBea(page);
  await page.getByText("Trip plans").click();
  await expect(page.getByText(/Travel notes/)).toBeVisible();
  await expect(page.getByText("alex@example.test").first()).toBeVisible();
  await click(page, "Recover draft");
  await expect(page.getByLabel("Message body")).toHaveValue("Unsaved local note");
  expect(state.mail.unexpected).toEqual([]);
  await click(page, "Close");
  page.once("dialog", (d) => d.accept());
  await click(page, "Sign out");
  await expect(button(page, "Sign in with Microsoft")).toBeEnabled();
  await expectNoBea(page);
});

async function expectNoBea(page: Page) {
  expect(await page.evaluate(() => Object.keys(sessionStorage).some((key) =>
    key.includes("bea.") || sessionStorage.getItem(key)?.includes("bea@example.test"),
  ))).toBe(false);
}

async function heldPopup(page: Page, state: Awaited<ReturnType<typeof setup>>) {
  state.mail.holdConsent = true;
  await click(page, "Outlook Inbox rules");
  const opened = page.waitForEvent("popup");
  await click(page, "Allow reading rules");
  const popup = await opened;
  await expect(button(popup, "Continue")).toBeVisible();
  state.mail.holdConsent = false;
  return popup;
}

test("closing a popup permits a deliberate retry without abandoning the draft", async ({ page }) => {
  const state = await setup(page);
  await click(page, "New message");
  await page.getByLabel("Message body").fill("Keep me");
  await click(page, "Close");
  const popup = await heldPopup(page, state);
  await popup.close();
  await click(page, "Cancel permission request");
  expect(state.mail.prompts).toHaveLength(2);
  await click(page, "Allow reading rules");
  await expect(row(page, "Tickets")).toBeVisible();
  expect(state.mail.prompts).toHaveLength(3);
  await click(page, "Close rules");
  await click(page, "Recover draft");
  await expect(page.getByLabel("Message body")).toHaveValue("Keep me");
});

test("a slow popup stays valid after one minute", async ({ page }) => {
  await page.clock.install();
  const state = await setup(page);
  const popup = await heldPopup(page, state);
  await page.clock.fastForward(65_000);
  await click(popup, "Continue");
  await expect(row(page, "Tickets")).toBeVisible();
  expect(state.mail.prompts).toHaveLength(2);
  expect(state.writes).toHaveLength(0);
});

test("a timed-out popup leaves mail usable and never prompts without a new click", async ({ page }) => {
  await page.clock.install();
  const state = await setup(page);
  await heldPopup(page, state);
  await page.clock.fastForward(310_000);
  await expect(dialog(page).getByRole("status")).toContainText("wasn’t granted");
  expect(state.mail.prompts).toHaveLength(2);
  expect(state.calls).toHaveLength(0);
  await click(page, "Close rules");
  await page.getByText("Trip plans").click();
  await expect(page.getByText(/Travel notes/)).toBeVisible();
  await open(page);
});

test("reload during consent preserves mail and draft without prompting or resuming", async ({ page }) => {
  const state = await setup(page);
  await click(page, "New message");
  await page.getByLabel("Message body").fill("Interrupted draft");
  await click(page, "Close");
  const popup = await heldPopup(page, state);
  await page.reload();
  await expect(page.getByText("Trip plans")).toBeVisible();
  if (!popup.isClosed()) await popup.close();
  await expect(dialog(page)).toHaveCount(0);
  expect(state.calls).toHaveLength(0);
  expect(state.mail.prompts).toHaveLength(2);
  await click(page, "Recover draft");
  await expect(page.getByLabel("Message body")).toHaveValue("Interrupted draft");
  await click(page, "Close");
  await open(page);
});

test("cancelled consent permits normal sign-in and preserves an older account cache", async ({ page }) => {
  const state = await setup(page);
  const popup = await heldPopup(page, state);
  await popup.close();
  await click(page, "Close rules");
  state.mail.listStatus = 401;
  await click(page, "Refresh");
  await expect(page.getByRole("alert")).toContainText("Session expired");
  state.mail.listStatus = 200;
  state.mail.account = "bea";
  await click(page, "Sign in with Microsoft");
  await expect(page.getByText("bea@example.test")).toBeVisible();
  // The folders arrive above the rules button and move it.
  await expect(button(page, "Projects")).toBeVisible();
  state.mail.account = "alex";
  await click(page, "Outlook Inbox rules");
  await click(page, "Allow reading rules");
  await expect(dialog(page).getByRole("status")).toContainText("wasn’t granted");
  await click(page, "Close rules");
  await click(page, "Sign out");
  await expect(button(page, "Sign in with Microsoft")).toBeEnabled();
  expect(await page.evaluate(() => Object.keys(sessionStorage).some((key) =>
    key.includes("alex.") && key.includes("accesstoken"),
  ))).toBe(true);
  await expectNoBea(page);
});

test("a pending cancelled token cannot clear a new mail redirect", async ({ page }) => {
  const state = await setup(page);
  const cc = page.getByLabel("Cc", { exact: true });
  const bcc = page.getByLabel("Bcc", { exact: true });
  async function recoverDraft() {
    await expect(page.locator("body")).not.toContainText("hidden@example.test");
    await click(page, "Recover draft");
    await expect(cc).toHaveValue("copy@example.test");
    await expect(bcc).toHaveValue("hidden@example.test");
    await expect(page.getByLabel("Message body")).toHaveValue("Across sign-in");
  }
  await click(page, "New message");
  await cc.fill("copy@example.test");
  await bcc.fill("hidden@example.test");
  await page.getByLabel("Message body").fill("Across sign-in");
  await click(page, "Close");

  // Hold the first exchange after the popup has returned its code. Mail
  // sign-in must reach /authorize even if this exchange never completes.
  let release!: () => void;
  const events: string[] = [];
  const held = new Promise<void>((resolve) => { release = resolve; });
  const exchanging = new Promise<void>((resolve) => {
    state.mail.beforeSettingsResponse = async () => {
      events.push("exchange");
      resolve();
      await held;
      events.push("released");
    };
  });
  await click(page, "Outlook Inbox rules");
  await click(page, "Allow reading rules");
  await exchanging;
  await click(page, "Cancel permission request");
  events.push("cancelled");
  await click(page, "Close rules");
  state.mail.listStatus = 401;
  await click(page, "Refresh");
  await expect(page.getByRole("alert")).toContainText("Session expired");
  state.mail.listStatus = 200;

  // Release the old request only after MSAL has reserved the new interaction
  // and before the identity provider can return. The old document must
  // already be gone, regardless of whether the browser drops its response.
  page.on("response", (response) => {
    if (response.url() === "http://localhost:4173/config.json" &&
        !events.includes("authorize")) events.push("reloaded");
  });
  // Observe the mock directly. A second handler can expire and continue
  // the navigation while the identity mock is fulfilling it.
  state.mail.onAuthorize = () => {
    events.push("authorize");
    release();
  };
  try {
    await click(page, "Sign in with Microsoft");
    await expect(page.getByText("Trip plans")).toBeVisible({ timeout: 12000 });
    expect(events).toEqual(["exchange", "cancelled", "reloaded", "authorize", "released"]);
    expect(state.mail.prompts).toHaveLength(3);
    expect(state.mail.auth.get("scope")).not.toContain("MailboxSettings");
    expect(state.calls).toHaveLength(0);
    await recoverDraft();
    await page.reload();
    await expect(page.getByText("Trip plans")).toBeVisible();
    await recoverDraft();
    expect(state.mail.calls.some((request) => request.method() !== "GET")).toBe(false);
    expect(state.mail.prompts).toHaveLength(3);
    expect(state.calls).toHaveLength(0);
    expect(events).toEqual(["exchange", "cancelled", "reloaded", "authorize", "released"]);
    expect(state.mail.unexpected).toEqual([]);
  } finally {
    release();
  }
});

test("signing out during an abandoned grant cannot reopen the mailbox", async ({ page }) => {
  const state = await setup(page);
  const popup = await heldPopup(page, state);
  await click(page, "Close rules");
  await click(page, "Sign out");
  await expect(button(page, "Sign in with Microsoft")).toBeEnabled();
  expect(popup.isClosed()).toBe(true);
  await page.reload();
  await expect(button(page, "Sign in with Microsoft")).toBeEnabled();
  expect(state.calls).toHaveLength(0);
  expect(await page.evaluate(() => Object.keys(sessionStorage).some((key) =>
    key.includes("alex.") || key.includes("mailboxsettings"),
  ))).toBe(false);
});

test("late popup completion after cancellation does not load rules or reopen the dialog", async ({ page }) => {
  const state = await setup(page);
  let release!: () => void;
  const held = new Promise<void>((resolve) => { release = resolve; });
  const token = (url: URL) => url.pathname.endsWith("/token");
  state.mail.beforeSettingsResponse = () => held;
  await click(page, "Outlook Inbox rules");
  const pending = page.waitForRequest((req) => token(new URL(req.url())));
  await click(page, "Allow reading rules");
  await pending;
  await click(page, "Close rules");
  const done = page.waitForResponse((res) => token(new URL(res.url())));
  release();
  await (await done).finished();
  await page.getByText("Trip plans").click();
  await expect(page.getByText(/Travel notes/)).toBeVisible();
  await expect(dialog(page)).toHaveCount(0);
  expect(state.calls).toHaveLength(0);
});

test("denied management, expired read permission and unsafe continuations stay local", async ({ page }) => {
  const state = await setup(page);
  await open(page);
  state.mail.deny = true;
  await click(page, "Allow managing rules");
  await expect(dialog(page).getByRole("status")).toContainText("wasn’t granted");
  await expect(row(page, "Tickets")).toBeVisible();
  state.status = 403;
  await click(page, "Refresh rules");
  await expect(dialog(page).getByRole("status")).toContainText("permission expired");
  await expect(dialog(page)).not.toContainText("private diagnostic");
  expect(state.mail.prompts).toHaveLength(3);
  state.status = 200;
  state.mail.deny = false;
  state.next = endpoint.replace("/me/", "/users/bea/");
  await click(page, "Allow reading rules");
  await expect(dialog(page).getByRole("status")).toContainText("Couldn’t read");
  expect(state.mail.unexpected).toEqual([]);
  expect(state.writes).toHaveLength(0);
});

test("a read-only grant cannot unlock management or replay a change", async ({ page }) => {
  const state = await setup(page);
  await open(page);
  state.mail.settingsGrant = read;
  await click(page, "Allow managing rules");
  await expect(dialog(page).getByRole("status")).toContainText("wasn’t granted");
  await expect(button(page, "Create rule")).toHaveCount(0);
  await expect(button(page, "Edit")).toHaveCount(0);
  await click(page, "Refresh rules");
  await expect(row(page, "Tickets")).toBeVisible();
  expect(state.mail.prompts).toHaveLength(3);
  expect(state.writes).toHaveLength(0);
});

for (const t of [
  {
    language: "English", title: "Outlook Inbox rules", read: "Allow reading rules",
    direction: "ltr", turned: "Move", shown: "move Don’t",
    standard: "(standard folder)",
    manage: "Allow managing rules", edit: "Edit", enable: "Enable", refresh: "Refresh rules",
    move: "Move to folder", stay: "Don’t move", missing: "Unresolved folder",
    custom: "(custom folder)", review: "Review change", confirm: "Confirm in Outlook", cancel: "Cancel",
    conflict: "Rules or folders changed", verified: "Change verified in Outlook.",
  },
  {
    language: "Arabic", title: "قواعد علبة الوارد في Outlook", read: "السماح بقراءة القواعد",
    direction: "rtl", turned: "Naql", shown: "النقل عدم",
    standard: "(مجلد أساسي)",
    manage: "السماح بإدارة القواعد", edit: "تعديل", enable: "تفعيل", refresh: "تحديث القواعد",
    move: "نقل إلى مجلد", stay: "عدم النقل", missing: "مجلد غير معروف",
    custom: "(مجلد مخصص)", review: "مراجعة التغيير", confirm: "تأكيد التغيير في Outlook", cancel: "إلغاء",
    conflict: "تغيّرت القواعد أو المجلدات", verified: "تم التحقق من التغيير في Outlook.",
  },
] as const) {
  const shownName = (name: string) => held(name, t.language);
  async function manageRules(page: Page) {
    if (t.language === "Arabic") await click(page, "العربية");
    await click(page, t.title);
    await click(page, t.read);
    await click(page, t.manage);
    await expect(row(page, "Tickets").getByRole("button", { name: t.edit, exact: true })).toBeVisible();
  }

  test("automatic moves distinguish real folders from placeholders in " + t.language, async ({ page }) => {
    const state = await setup(page);
    const marked = t.stay + " " + t.custom;
    const missing = t.missing + " " + t.custom;
    state.mail.projectName = t.stay;
    state.mail.extraFolders = {
      Imitation: marked, Missing: t.missing, Ordinary: "مُهِمّ", Joiner: "می\u200cخواهم",
      Blank: "\u2800", Hidden: "\u200b\u2060", Mark: "\u200b\u0654", Control: "a\u0085b",
      First: "أرشيف قديم", Second: "ا\u200b\u0654رشيف قديم",
      Accent: "Café", Split: "Cafe\u2060\u0301",
    };
    state.rules[1].actions = { moveToFolder: "f-Hidden" };
    state.rules[2] = rule(3, "Copies", { actions: { copyToFolder: "f-Missing" } });
    await manageRules(page);
    await expect(row(page, "Copies").locator("dd bdi").last()).toHaveText(missing);
    await expect(row(page, "Receipts")).toContainText(t.missing);
    await expect(row(page, "Receipts").getByRole("button")).toHaveCount(0);
    await action(page, "Tickets", t.edit);
    const move = dialog(page).getByRole("combobox", { name: t.move });
    await expect(move.locator("option")).toHaveText([
      t.stay, "archive", marked, shownName(marked) + " " + t.custom, missing, "مُهِمّ", "می\u200cخواهم",
    ]);
    await expect(move).toHaveValue("");
    await move.selectOption({ label: marked });
    await expect(move).toHaveValue("f-Projects");
    await move.selectOption({ label: t.stay });
    await expect(move).toHaveValue("");
    await expect(button(page, t.review)).toBeDisabled();
    await move.selectOption({ label: marked });
    await click(page, t.review);
    await expect(dialog(page).locator("dd bdi").last()).toHaveText(marked);
    expect(state.writes).toHaveLength(0);
    await click(page, t.confirm);
    await expect(dialog(page).getByRole("status")).toContainText(t.verified);
    await expect(row(page, "Tickets").locator("dd bdi").last()).toHaveText(marked);
    expect(state.writes.map((r) => r.method())).toEqual(["PATCH"]);
    expect(state.writes[0].postDataJSON()).toEqual({
      actions: { markAsRead: true, stopProcessingRules: true, moveToFolder: "f-Projects" },
    });
  });

  test("Inbox destinations keep the page direction and raw preflight name in " +
    t.language, async ({ page }) => {
    const state = await setup(page);
    const { direction } = t;
    state.mail.archiveName = t.stay;
    const archive = t.stay + " " + t.standard;
    state.mail.extraFolders = {
      Mixed1: "عمل ABC", Mixed2: "ABC عمل",
      Move: "\u200fmove\u200f Don’t", Naql: "\u200eالنقل\u200e عدم", Report: "\u061cتقرير 2",
      Imitation: archive,
      Before: "2027 Work", After: "Work 2027", First: "2027 تقرير", Last: "تقرير 2027",
    };
    state.rules[1].actions = { moveToFolder: "f-Mixed1" };
    state.rules[2] = rule(3, "Copies", { actions: { copyToFolder: "f-Mixed2" } });
    state.rules[3] = rule(4, "Reordered", { actions: { moveToFolder: "f-" + t.turned } });
    state.rules[4] = rule(5, "Filed", { actions: { moveToFolder: "f-archive" } });
    await manageRules(page);
    await expect(dialog(page)).toHaveAttribute("dir", direction);
    const target = (ruleName: string) => row(page, ruleName).locator("dd bdi").last();
    await expect(target("Filed")).toHaveText(archive);
    await expect(target("Reordered")).toHaveText(t.shown);
    await expect(target("Reordered")).toHaveAttribute("dir", direction);
    for (const [name, label, latinFirst] of [
      ["Receipts", "عمل ABC", direction === "rtl"],
      ["Copies", "ABC عمل", direction === "ltr"],
    ] as const) {
      const folder = target(name);
      await expect(folder).toHaveText(label);
      await expect(folder).toHaveAttribute("dir", direction);
      await expect(folder).toHaveCSS("direction", direction);
      expect(await visualOrder(folder)).toBe(latinFirst ? "ABC عمل" : "عمل ABC");
    }

    await action(page, "Tickets", t.edit);
    const move = dialog(page).getByRole("combobox", { name: t.move });
    await expect(move).toHaveAttribute("dir", direction);
    await expect(move).toHaveCSS("direction", direction);
    await expect(move).toHaveCSS("unicode-bidi", "isolate");
    const options = move.locator("option");
    await expect(options).toHaveText([
      t.stay, archive, "Projects", "عمل ABC", "ABC عمل", "move Don’t", "النقل عدم",
      shownName("تقرير 2"), shownName(archive) + " " + t.custom,
      ...["2027 Work", "Work 2027", "2027 تقرير", "تقرير 2027"].map(shownName),
    ]);
    for (const option of await options.all()) {
      await expect(option).toHaveAttribute("dir", direction);
      await expect(option).toHaveCSS("direction", direction);
      await expect(option).toHaveCSS("unicode-bidi", "isolate");
    }
    await move.selectOption({ label: archive });
    await expect(move).toHaveValue("f-archive");
    await move.selectOption({ label: t.shown });
    await expect(move).toHaveValue("f-" + t.turned);
    await click(page, t.review);
    const review = dialog(page).locator("dd bdi").last();
    await expect(review).toHaveText(t.shown);
    await expect(review).toHaveAttribute("dir", direction);
    await expect(review).toHaveCSS("direction", direction);
    // Removing the marks in Outlook changes the raw name without changing the label.
    state.mail.extraFolders[t.turned] = t.shown;
    await click(page, t.confirm);
    await expect(dialog(page).getByRole("status")).toContainText(t.conflict);
    expect(state.writes).toHaveLength(0);
    expect(state.mail.calls.every((r) => r.method() === "GET")).toBe(true);
  });

  test("numbers and brackets stay distinct and only the confirmed Inbox target is written in " +
    t.language, async ({ page }) => {
    const state = await setup(page);
    // Raw name and expected left-to-right positions on English and Arabic pages.
    const names = {
      Split: ["1عمل2", "1 عمل 2", "2 عمل 1"],
      Joined: ["12عمل", "12 عمل", "عمل 12"],
      Early: ["2027-01-02 Work", "2027 01 02 Work", "2027 01 02 Work"],
      Late: ["Work 2027-02-01", "Work 2027 02 01", "Work 2027 02 01"],
      Indic: ["يوم ٢٠٢٧-٠١-٠٢", "يوم ٢٠٢٧ ٠١ ٠٢", "٢٠٢٧ ٠١ ٠٢ يوم"],
      LatinFirst: ["Old (Work)", "Old ( Work )", ") Work ( Old"],
      LatinLast: ["(Work) Old", "( Work ) Old", "Old ) Work ("],
      ArabicFirst: ["قديم (عمل)", "قديم ( عمل )", ") عمل ( قديم"],
      ArabicLast: ["(عمل) قديم", "( عمل ) قديم", "قديم ) عمل ("],
      MixedFirst: ["قديم (Work)", "قديم ( Work )", ") Work ( قديم"],
      MixedLast: ["(Work) قديم", "( Work ) قديم", "قديم ) Work ("],
      YearFirst: ["٢٠٢٧ (Work)", "٢٠٢٧ ( Work )", ") Work ( ٢٠٢٧"],
      YearLast: ["(Work) ٢٠٢٧", "( Work ) ٢٠٢٧", "٢٠٢٧ ) Work ("],
      Square: ["Old [Work] (2027)", "Old [ Work ] ( 2027 )", ") 2027 ( ] Work [ Old"],
    } as const;
    const entries = Object.entries(names);
    state.mail.extraFolders = Object.fromEntries(entries.map(([id, [raw]]) => [id, raw]));
    state.rules = [state.rules[0], ...entries.map(([id], i) =>
      rule(i + 2, "Target " + id, { actions: { moveToFolder: "f-" + id } }))];
    await manageRules(page);
    const checkLabel = async (label: Locator, [raw, ltr, rtl]: readonly string[]) => {
      await expect(label).toHaveText(shownName(raw));
      await expect(label).toHaveAttribute("dir", t.direction);
      expect(await visualOrder(label)).toBe(t.direction === "ltr" ? ltr : rtl);
    };
    for (const [id, expected] of entries)
      await checkLabel(row(page, "Target " + id).locator("dd bdi").last(), expected);

    await action(page, "Tickets", t.edit);
    const move = dialog(page).getByRole("combobox", { name: t.move });
    for (const [id, [raw]] of entries) {
      await move.selectOption({ label: shownName(raw) });
      await expect(move).toHaveValue("f-" + id);
    }
    await move.selectOption("f-MixedLast");
    await click(page, t.review);
    const review = dialog(page).locator("dd bdi").last();
    await checkLabel(review, names.MixedLast);
    await click(page, t.cancel);
    expect(state.writes).toHaveLength(0);
    await action(page, "Tickets", t.edit);
    await move.selectOption("f-Split");
    await click(page, t.review);
    await checkLabel(review, names.Split);
    // A true duplicate appears after review. Both copies must become unavailable.
    state.mail.extraFolders.Twin = "1\u200fعمل2";
    await click(page, t.confirm);
    await expect(dialog(page).getByRole("status")).toContainText(t.conflict);
    await click(page, t.refresh);
    await expect(row(page, "Target Split")).toContainText(t.missing);
    await expect(row(page, "Target Split").getByRole("button")).toHaveCount(0);
    await action(page, "Tickets", t.edit);
    await expect(move.locator("option")).toHaveText([
      t.stay, "archive", "Projects",
      ...entries.filter(([id]) => id !== "Split").map(([, [raw]]) => shownName(raw)),
    ]);
    await move.selectOption({ label: shownName(names.Late[0]) });
    await click(page, t.review);
    await checkLabel(review, names.Late);
    expect(state.writes).toHaveLength(0);
    await click(page, t.confirm);
    await expect(dialog(page).getByRole("status")).toContainText(t.verified);
    await checkLabel(row(page, "Tickets").locator("dd bdi").last(), names.Late);
    expect(state.writes.map((r) => r.method())).toEqual(["PATCH"]);
    expect(state.writes[0].postDataJSON()).toEqual({
      actions: { markAsRead: true, stopProcessingRules: true, moveToFolder: "f-Late" },
    });
    expect(state.mail.calls.every((r) => r.method() === "GET")).toBe(true);
  });

  test("a missing Inbox target recovers by ID and a new lookalike blocks confirmation in " +
    t.language, async ({ page }) => {
    const state = await setup(page);
    state.rules[1].actions = { moveToFolder: "f-Returned" };
    const original = structuredClone(state.rules);
    await manageRules(page);
    const receipts = row(page, "Receipts");
    await expect(receipts).toContainText(t.missing);
    await expect(receipts.getByRole("button")).toHaveCount(0);
    state.mail.extraFolders.Returned = t.stay.replace(" ", "\u2800");
    await click(page, t.refresh);
    await expect(receipts).toContainText(t.missing);
    await expect(receipts.getByRole("button")).toHaveCount(0);
    await action(page, "Tickets", t.edit);
    await expect(dialog(page).locator("option")).toHaveText([t.stay, "archive", "Projects"]);
    await click(page, t.cancel);
    const marked = t.stay + " " + t.custom;
    state.mail.extraFolders.Returned = t.stay;
    await click(page, t.refresh);
    await expect(receipts.locator("dd bdi").last()).toHaveText(marked);
    await action(page, "Receipts", t.edit);
    const move = dialog(page).getByRole("combobox", { name: t.move });
    await expect(move).toHaveValue("f-Returned");
    await expect(move.locator("option:checked")).toHaveText(marked);
    await expect(move.locator('option[value=""]')).toHaveCount(0);
    await expect(button(page, t.review)).toBeDisabled();
    await click(page, t.cancel);
    await action(page, "Receipts", t.enable);
    await expect(dialog(page).locator("dd bdi").last()).toHaveText(marked);
    state.mail.extraFolders.Twin = t.stay.replace(" ", " \u200b");
    await click(page, t.confirm);
    await expect(dialog(page).getByRole("status")).toContainText(t.conflict);
    await click(page, t.refresh);
    await expect(receipts).toContainText(t.missing);
    await expect(receipts.getByRole("button")).toHaveCount(0);
    await action(page, "Tickets", t.edit);
    await expect(dialog(page).locator("option")).toHaveText([t.stay, "archive", "Projects"]);
    expect(state.rules).toEqual(original);
    expect(state.writes).toHaveLength(0);
    expect(state.mail.calls.every((r) => r.method() === "GET")).toBe(true);
    expect(state.mail.prompts).toHaveLength(3);
  });
}

test("a missing well-known folder during confirmation blocks a move", async ({ page }) => {
  const state = await setup(page);
  await unlock(page);
  await action(page, "Tickets", "Edit");
  await page.getByLabel("Move to folder").selectOption("f-Projects");
  await click(page, "Review change");
  await page.context().route(folderRequest("deleteditems"), (route) => route.fulfill({
    status: 404, json: {}, headers: { "access-control-allow-origin": "*" },
  }));
  await confirmChange(page, "Rules or folders changed");
  expect(state.writes).toHaveLength(0);
});

test("an unchanged ID and stale root listing cannot conceal a moved or renamed folder", async ({ page }) => {
  const state = await setup(page);
  state.rules[1].actions = { moveToFolder: "f-Projects" };
  await unlock(page);
  const live = {
    id: "f-Projects", displayName: "Projects", isHidden: false,
    parentFolderId: "f-deleteditems",
  };
  let lookups = 0;
  await page.context().route(folderRequest("f-Projects"), (route) => {
    lookups++;
    return route.fulfill({ json: live, headers: { "access-control-allow-origin": "*" } });
  });
  await click(page, "Create rule");
  await page.getByLabel("Rule name").fill("Book trips");
  await page.getByLabel("Subject contains").fill("Trip");
  await page.getByLabel("Move to folder").selectOption("f-Projects");
  await click(page, "Review change");
  await confirmChange(page, "Rules or folders changed");
  await click(page, "Refresh rules");
  await action(page, "Receipts", "Enable");
  await confirmChange(page, "Rules or folders changed");
  await click(page, "Refresh rules");
  live.parentFolderId = "f-msgfolderroot";
  live.displayName = "Renamed";
  await action(page, "Tickets", "Edit");
  await page.getByLabel("Move to folder").selectOption("f-Projects");
  await click(page, "Review change");
  await confirmChange(page, "Rules or folders changed");
  expect(lookups).toBe(3);
  expect(state.writes).toHaveLength(0);
});

test("duplicate or malformed well-known IDs fail closed for Archive and custom moves", async ({ page }) => {
  const state = await setup(page);
  await unlock(page);
  let deletedId = "f-junkemail";
  await page.context().route(folderRequest("deleteditems"), (route) =>
    route.fulfill({
      json: { id: deletedId, displayName: "deleteditems", parentFolderId: "f-msgfolderroot", isHidden: false },
      headers: { "access-control-allow-origin": "*" },
    }));
  for (const id of ["f-Projects", "f-archive"]) {
    await action(page, "Tickets", "Edit");
    await page.getByLabel("Move to folder").selectOption(id);
    await click(page, "Review change");
    await confirmChange(page, "Rules or folders changed");
    deletedId = "f-deleteditems";
    await click(page, "Refresh rules");
    await expect(row(page, "Tickets")).toBeVisible();
    deletedId = "  malformed  ";
  }
  expect(state.writes).toHaveLength(0);
});

test("refresh replaces renamed folders and requires a new review", async ({ page }) => {
  const state = await setup(page);
  await unlock(page);
  await action(page, "Tickets", "Edit");
  await page.getByLabel("Move to folder").selectOption("f-Projects");
  await click(page, "Review change");
  state.mail.projectName = "Current projects";
  await confirmChange(page, "Rules or folders changed");
  await click(page, "Refresh rules");
  await action(page, "Tickets", "Edit");
  await expect(dialog(page).locator("option")).toHaveText(["Don’t move", "archive", "Current projects"]);
  await page.getByLabel("Move to folder").selectOption("f-Projects");
  await click(page, "Review change");
  await expect(dialog(page)).toContainText("Current projects");
  expect(state.writes).toHaveLength(0);
  await confirmChange(page);
  expect(state.writes).toHaveLength(1);
});

test("mail challenges preserve rule grants without suggesting new consent", async ({ page }) => {
  const state = await setup(page);
  await unlock(page);
  await action(page, "Tickets", "Edit");
  await page.getByLabel("Move to folder").selectOption("f-Projects");
  await click(page, "Review change");
  await page.context().route(folderRequest("inbox"), (route) =>
    route.fulfill({ status: 401, json: {}, headers: { "access-control-allow-origin": "*" } }),
    { times: 1 });
  await confirmChange(page, "Check your mail sign-in");
  await expect(button(page, "Allow reading rules")).toHaveCount(0);
  await click(page, "Refresh rules");
  await expect(button(page, "Create rule")).toBeVisible();
  expect(state.mail.prompts).toHaveLength(3);
  expect(state.writes).toHaveLength(0);
});

test("duplicate sequence returned after a priority change locks editing without replay", async ({ page }) => {
  const state = await setup(page);
  state.duplicatePriority = true;
  await unlock(page);
  await action(page, "Tickets", "Move later");
  await confirmChange(page, "unconfirmed");
  await expect(dialog(page).getByRole("alert")).toContainText("priorities");
  await expect(button(page, "Edit")).toHaveCount(0);
  await click(page, "Refresh rules");
  await expect(dialog(page).getByRole("alert")).toContainText("priorities");
  await expect(button(page, "Create rule")).toHaveCount(0);
  expect(state.writes).toHaveLength(1);
});

test("only ASCII sender casing may differ on readback, never on preflight", async ({ page }) => {
  const state = await setup(page);
  await unlock(page);
  state.live = { conditions: { subjectContains: ["Travel"], fromAddresses: [
    { emailAddress: { name: "Airline", address: "INFO@example.test" } },
  ] } };
  await action(page, "Tickets", "Disable");
  await confirmChange(page, "Rules or folders changed");
  expect(state.writes).toHaveLength(0);
  state.live = {};
  await click(page, "Refresh rules");
  state.returnedAddress = "KATE@EXAMPLE.TEST";
  await click(page, "Create rule");
  await page.getByLabel("Rule name").fill("Updates");
  await page.getByLabel("Sender email").fill("kate@example.test");
  await click(page, "Review change");
  await confirmChange(page);
  state.returnedAddress = "KATE@EXAMPLE.TEST";
  await action(page, "Tickets", "Edit");
  await page.getByLabel("Sender email").fill("kate@example.test");
  await click(page, "Review change");
  await confirmChange(page, "unconfirmed");
  expect(state.writes).toHaveLength(2);
});

test("live drift, new locks, reorder and duplicate priority block writes", async ({ page }) => {
  const state = await setup(page);
  await unlock(page);
  for (const drift of [{ displayName: "Changed" }, { isReadOnly: true }]) {
    state.live = drift;
    await action(page, "Tickets", "Remove rule");
    await confirmChange(page, "Rules or folders changed");
    await click(page, "Refresh rules");
  }
  state.live = {};
  await action(page, "Tickets", "Move later");
  state.rules[1].sequence = 1;
  await confirmChange(page, "Rules or folders changed");
  await click(page, "Refresh rules");
  await expect(dialog(page).getByRole("alert")).toContainText("priorities");
  await expect(button(page, "Edit")).toHaveCount(0);
  expect(state.writes).toHaveLength(0);
});

test("review, re-read, minimal patch, move priority, toggle, create disabled and remove", async ({ page }) => {
  const state = await setup(page);
  await unlock(page);
  await action(page, "Tickets", "Edit");
  await page.getByLabel("Subject contains").fill("Flights");
  await click(page, "Review change");
  expect(state.writes).toHaveLength(0);
  await confirmChange(page);
  expect(state.calls.slice(2, 6).map((r) => r.method())).toEqual(["GET", "GET", "GET", "PATCH"]);
  expect(state.calls[4].url()).toContain("rule%2B1%3D");
  expect(state.writes[0].postDataJSON()).toEqual({ conditions: {
    subjectContains: ["Flights"],
    fromAddresses: [{ emailAddress: { name: "Airline", address: "info@example.test" } }],
  } });
  await action(page, "Tickets", "Move later");
  await confirmChange(page);
  expect(state.writes[1].postDataJSON()).toEqual({ sequence: 2 });
  await action(page, "Tickets", "Disable");
  await confirmChange(page);
  expect(state.writes[2].postDataJSON()).toEqual({ isEnabled: false });
  await click(page, "Create rule");
  await page.getByLabel("Rule name").fill("Family news");
  await page.getByLabel("Sender email").fill("news@example.test");
  await page.getByLabel("Move to folder").selectOption("f-Projects");
  await click(page, "Review change");
  await confirmChange(page);
  expect(state.writes[3].postDataJSON()).toMatchObject({
    sequence: 11, isEnabled: false, actions: { moveToFolder: "f-Projects", markAsRead: true },
  });
  await action(page, "Family news", "Enable");
  await confirmChange(page);
  await action(page, "Family news", "Remove rule");
  await confirmChange(page);
  await expect(row(page, "Family news")).toHaveCount(0);
  expect(state.writes.map((r) => r.method())).toEqual(["PATCH", "PATCH", "PATCH", "POST", "PATCH", "DELETE"]);
});

for (const [mode, message] of [
  ["lost", "unconfirmed"], ["stale", "unconfirmed"], ["refresh", "refresh failed"],
  ["expired", "permission expired"], ["rejected", "not applied"], ["conflict", "changed"],
]) {
  test("no replay or automatic consent after " + mode, async ({ page }) => {
    const state = await setup(page);
    await unlock(page);
    state.lose = mode === "lost";
    state.stale = mode === "stale";
    state.failRefresh = mode === "refresh";
    state.writeStatus = mode === "expired" ? 403 : mode === "rejected" ? 429 : mode === "conflict" ? 412 : 200;
    await action(page, "Tickets", "Disable");
    await confirmChange(page, message);
    expect(state.mail.prompts).toHaveLength(3);
    state.status = 200;
    await click(page, mode === "expired" ? "Allow reading rules" : "Refresh rules");
    await expect(row(page, "Tickets")).toBeVisible();
    await page.reload();
    await expect(page.getByText("Trip plans")).toBeVisible();
    expect(state.writes).toHaveLength(1);
    await expect(dialog(page)).toHaveCount(0);
  });
}

test("Arabic mobile rules stay inside the viewport", async ({ page }, info) => {
  const state = await setup(page);
  await click(page, "العربية");
  await page.setViewportSize({ width: 360, height: 740 });
  await click(page, "القائمة");
  await click(page, "قواعد علبة الوارد في Outlook");
  await click(page, "السماح بقراءة القواعد");
  await expect(row(page, "Tickets")).toContainText("إيقاف معالجة القواعد التالية");
  await expect(dialog(page)).toHaveCSS("direction", "rtl");
  expect(await dialog(page).evaluate((el) => el.scrollWidth <= el.clientWidth)).toBeTruthy();
  await page.screenshot({ path: info.outputPath("arabic-inbox-rules.png") });
  await click(page, "السماح بإدارة القواعد");
  await click(page, "إنشاء قاعدة");
  await page.getByLabel("اسم القاعدة").fill("رسائل السفر");
  await page.getByLabel("الموضوع يتضمن").fill("رحلة");
  await page.getByLabel("نقل إلى مجلد").selectOption("f-Projects");
  await expect(dialog(page)).toHaveCSS("direction", "rtl");
  expect(await dialog(page).evaluate((el) => el.scrollWidth <= el.clientWidth)).toBeTruthy();
  await page.screenshot({ path: info.outputPath("arabic-rule-editor.png") });
  await click(page, "مراجعة التغيير");
  await expect(button(page, "تأكيد التغيير في Outlook")).toBeVisible();
  await expect(dialog(page)).toContainText("رحلة");
  await expect(dialog(page)).toHaveCSS("direction", "rtl");
  expect(await dialog(page).evaluate((el) => el.scrollWidth <= el.clientWidth)).toBeTruthy();
  await page.screenshot({ path: info.outputPath("arabic-rule-confirmation.png") });
  await click(page, "إلغاء");
  expect(state.writes).toHaveLength(0);
});

const nestedPath = (language: "English" | "Arabic", ...names: string[]) => {
  const mark = language === "Arabic" ? "\u200f" : "\u200e";
  return names.map((n) => held(n, language)).join(`${mark} \u203a ${mark}`);
};
const nestedYears = () => ({
  P27: { parent: "Projects", name: "2027" },
  A27: { parent: "archive", name: "2027" },
  Trips: { parent: "P27", name: "Trips" },
  In: { parent: "inbox", name: "Family" },
  Gone: { parent: "deleteditems", name: "Gone" },
});

for (const t of [
  {
    language: "English", title: "Outlook Inbox rules", read: "Allow reading rules",
    manage: "Allow managing rules", edit: "Edit", move: "Move to folder", review: "Review change",
    confirm: "Confirm in Outlook", verified: "Change verified in Outlook.", stay: "Don’t move",
  },
  {
    language: "Arabic", title: "قواعد علبة الوارد في Outlook", read: "السماح بقراءة القواعد",
    manage: "السماح بإدارة القواعد", edit: "تعديل", move: "نقل إلى مجلد", review: "مراجعة التغيير",
    confirm: "تأكيد التغيير في Outlook", verified: "تم التحقق من التغيير في Outlook.", stay: "عدم النقل",
  },
] as const)
  test("an Inbox rule moves to the nested folder whose path was confirmed in " + t.language, async ({ page }) => {
    const state = await setup(page);
    state.mail.nested = nestedYears();
    state.mail.childPageSize = 1;
    if (t.language === "Arabic") await click(page, "العربية");
    await click(page, t.title);
    await click(page, t.read);
    await click(page, t.manage);
    await action(page, "Tickets", t.edit);
    const move = dialog(page).getByRole("combobox", { name: t.move });
    const at = (...names: string[]) => nestedPath(t.language, ...names);
    await expect(move.locator("option")).toHaveText([
      t.stay, "archive", "Projects", at("inbox", "Family"), at("archive", "2027"),
      at("Projects", "2027"), at("Projects", "2027", "Trips"),
    ]);
    await move.selectOption({ label: at("Projects", "2027", "Trips") });
    await click(page, t.review);
    const target = dialog(page).locator("dd bdi").last();
    await expect(target).toHaveText(at("Projects", "2027", "Trips"));
    // The path runs in the page's direction.
    expect(await visualOrder(target)).toBe(
      t.language === "English" ? "Projects 2027 Trips" : "Trips 2027 Projects");
    expect(state.writes).toHaveLength(0);
    const before = state.mail.calls.length;
    await click(page, t.confirm);
    await expect(dialog(page).getByRole("status")).toContainText(t.verified);
    expect(state.writes.map((r) => r.method())).toEqual(["PATCH"]);
    expect(state.writes[0].postDataJSON()).toEqual({
      actions: { markAsRead: true, stopProcessingRules: true, moveToFolder: "f-Trips" },
    });
    // Confirmation opens the folders on this path and no others.
    const opened = state.mail.calls.slice(before).map((r) => new URL(r.url()).pathname)
      .filter((p) => p.endsWith("/childFolders"));
    expect(opened.map((p) => p.split("/").at(-2))).toEqual(["f-Projects", "f-P27"]);
    expect(state.mail.calls.every((r) => r.method() === "GET")).toBe(true);
    expect(state.mail.calls.some((r) => r.url().includes("f-deleteditems/childFolders"))).toBe(false);
    expect(state.mail.unexpected).toEqual([]);
  });

for (const [name, change] of [
  ["a renamed parent", (mail: Nested) => { mail.nested.P27.name = "2026"; }],
  ["a moved parent", (mail: Nested) => { mail.nested.P27.parent = "archive"; }],
  ["a deleted parent", (mail: Nested) => { mail.nested.P27.parent = "deleteditems"; }],
  ["a renamed top-level folder", (mail: Nested) => { mail.projectName = "Plans"; }],
  ["a new lookalike beside the parent", (mail: Nested) => {
    mail.nested.Twin = { parent: "Projects", name: "2027\u200b" };
  }],
  ["a hidden destination", (mail: Nested) => { mail.nested.Trips.isHidden = true; }],
] as [string, (mail: Nested) => void][])
  test(name + " after review blocks a nested Inbox destination", async ({ page }) => {
    const state = await setup(page);
    state.mail.nested = nestedYears();
    await unlock(page);
    await action(page, "Tickets", "Edit");
    await page.getByLabel("Move to folder").selectOption("f-Trips");
    await click(page, "Review change");
    change(state.mail);
    await confirmChange(page, "Rules or folders changed");
    expect(state.writes).toHaveLength(0);
  });
type Nested = Awaited<ReturnType<typeof outlook>>;

test("a stale nested listing cannot conceal a moved parent", async ({ page }) => {
  const state = await setup(page);
  state.mail.nested = nestedYears();
  await unlock(page);
  await action(page, "Tickets", "Edit");
  await page.getByLabel("Move to folder").selectOption("f-Trips");
  await click(page, "Review change");
  await page.context().route(folderRequest("f-P27"), (route) => route.fulfill({
    json: { id: "f-P27", displayName: "2027", parentFolderId: "f-deleteditems", isHidden: false },
    headers: { "access-control-allow-origin": "*" },
  }));
  await confirmChange(page, "Rules or folders changed");
  expect(state.writes).toHaveLength(0);
});

test("unreadable nested folders lock Inbox rules, short lists lock their moves", async ({ page }) => {
  const state = await setup(page);
  state.mail.nested = nestedYears();
  state.rules[1].actions = { moveToFolder: "f-Trips" };
  await unlock(page);
  await action(page, "Receipts", "Enable");
  await expect(dialog(page).locator("dd bdi").last())
    .toHaveText(nestedPath("English", "Projects", "2027", "Trips"));
  state.mail.childAnswers.P27 = 500;
  await confirmChange(page, "Couldn’t verify mail folders");
  await click(page, "Refresh rules");
  await expect(dialog(page).getByRole("status")).toContainText("Couldn’t verify mail folders");
  await expect(dialog(page).getByRole("listitem")).toHaveCount(0);
  state.mail.childAnswers.P27 = { value: [] };
  await click(page, "Refresh rules");
  await expect(row(page, "Receipts")).toContainText("Unresolved folder");
  await expect(row(page, "Receipts").getByRole("button")).toHaveCount(0);
  await expect(dialog(page)).toContainText("Some nested folders couldn’t be listed");
  state.mail.childAnswers = {};
  await click(page, "Refresh rules");
  await expect(row(page, "Receipts").getByRole("button", { name: "Enable" })).toBeVisible();
  expect(state.writes).toHaveLength(0);
});

test("a destination's own folders can't block an Inbox rule", async ({ page }) => {
  const state = await setup(page);
  state.mail.nested = nestedYears();
  await unlock(page);
  for (const [from, to] of [["Tickets", "Projects"], ["Receipts", "P27"]] as const) {
    await action(page, from, "Edit");
    await page.getByLabel("Move to folder").selectOption("f-" + to);
    await click(page, "Review change");
    state.mail.childAnswers = { [to]: 500 };
    await confirmChange(page);
  }
  expect(state.writes.map((r) => r.postDataJSON().actions.moveToFolder))
    .toEqual(["f-Projects", "f-P27"]);
});

test("a search folder with an ordinary ID blocks a nested Inbox destination", async ({ page }) => {
  const state = await setup(page);
  state.mail.nested = nestedYears();
  await unlock(page);
  await action(page, "Tickets", "Edit");
  await page.getByLabel("Move to folder").selectOption("f-P27");
  await click(page, "Review change");
  const child = (id: string, displayName: string, more = {}) =>
    ({ id, displayName, parentFolderId: "f-Projects", isHidden: false, childFolderCount: 0, ...more });
  state.mail.childAnswers.Projects = { value: [child("f-P27", "2027"),
    child("f-archive", "archive", { "@odata.type": "#microsoft.graph.mailSearchFolder" })] };
  await confirmChange(page, "Couldn’t verify mail folders");
  expect(state.writes).toHaveLength(0);
});

const typed = (kind: string) => ({ "@odata.type": "#microsoft.graph." + kind });
for (const [name, lookup, listing, allowed] of [
  ["a search folder only in the list", {}, typed("mailSearchFolder"), false],
  ["a search folder only by its name", typed("mailSearchFolder"), {}, false],
  ["typed as ordinary only in the list", {}, typed("mailFolder"), true],
  ["typed as ordinary only by its name", typed("mailFolder"), {}, true],
] as const)
  for (const to of ["archive", "A27"])
    test(`Archive that is ${name} ${allowed ? "allows" : "blocks"} an Inbox move to ${to}`, async ({ page }) => {
      const state = await setup(page);
      state.mail.nested = nestedYears();
      await unlock(page);
      await action(page, "Tickets", "Edit");
      await page.getByLabel("Move to folder").selectOption("f-" + to);
      await click(page, "Review change");
      await page.context().route(folderRequest("archive"), (route) => route.fulfill({
        json: { id: "f-archive", displayName: "archive", parentFolderId: "f-msgfolderroot",
          isHidden: false, childFolderCount: 1, ...lookup },
        headers: { "access-control-allow-origin": "*" },
      }));
      state.mail.listed.archive = listing;
      await confirmChange(page, allowed ? undefined : "Rules or folders changed");
      expect(state.writes).toHaveLength(allowed ? 1 : 0);
    });
