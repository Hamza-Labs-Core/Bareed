import { expect, type Page, type Request } from "@playwright/test";
import type { Rule } from "../src/rules";
import { login, outlook, test } from "./outlook";

const folderRoot = "https://graph.microsoft.com/v1.0/me/mailFolders/";
const folderRequest = (id: string) => (url: URL) =>
  url.origin + url.pathname === folderRoot + id;
const endpoint = folderRoot + "inbox/messageRules";
const read = "MailboxSettings.Read";
const manage = "MailboxSettings.ReadWrite";
const button = (page: Page, name: string) => page.getByRole("button", { name, exact: true });
const dialog = (page: Page) => page.getByRole("dialog");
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
