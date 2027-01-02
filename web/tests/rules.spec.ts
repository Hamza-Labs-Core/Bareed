import { readFile } from "node:fs/promises";
import { expect, type Page } from "@playwright/test";
import { held, login, outlook, test } from "./outlook";

const key = "bareed.rules.v1.alex.9188040d-6c67-4c5b-b112-36a304b66dad";
const button = (page: Page, name: string) =>
  page.getByRole("button", { name, exact: true });
const panel = (page: Page) =>
  page.getByRole("dialog", { name: "Rules", exact: true });
const person = (address: string) => ({ emailAddress: { address } });
interface Mail {
  id: string;
  changeKey: string;
  parentFolderId: string;
  [key: string]: unknown;
}
const mail = (id: string, change: Record<string, unknown> = {}): Mail => ({
  id,
  changeKey: id + "-1",
  parentFolderId: "f-inbox",
  subject: "Invoice " + id,
  from: person("maya@example.test"),
  toRecipients: [person("alex@example.test")],
  receivedDateTime: "2026-12-31T19:00:00Z",
  isRead: false,
  hasAttachments: false,
  isDraft: false,
  flag: { flagStatus: "notFlagged" },
  ...change,
});
interface Rule {
  id: string;
  name: string;
  enabled: boolean;
  [key: string]: unknown;
}
const rule = (id: string, change: Record<string, unknown> = {}): Rule => ({
  id,
  name: "Rule " + id,
  enabled: true,
  folder: "f-inbox",
  mode: "all",
  conditions: [{ field: "subject", op: "contains", value: "INVOICE" }],
  exceptions: [],
  actions: { read: true, move: "f-Projects" },
  stop: false,
  ...change,
});

const roles = [
  "inbox",
  "drafts",
  "sentitems",
  "archive",
  "junkemail",
  "deleteditems",
  "outbox",
];

// A small mailbox in front of the shared fixture. Only requests that rules make
// are answered here. Everything else falls back to outlook().
async function mailbox(page: Page, mails: Mail[], rules?: unknown) {
  const provider = await outlook(page);
  const state = {
    provider,
    mails,
    folders: [...roles, "Projects", "Clients"].map((name) => ({
      id: "f-" + name,
      displayName: name,
      parentFolderId: "root",
      unreadItemCount: 0,
      isHidden: false,
    })),
    // Changes to folders in the root listing only.
    listed: {} as Record<string, object>,
    // Replaces the answer for one folder name or ID. A number is a status.
    special: {} as Record<string, unknown>,
    scans: 0,
    folderReads: [] as string[],
    // Folders whose inside was listed, in order, and answers that replace one.
    opened: [] as string[],
    inside: {} as Record<string, unknown>,
    // Which of the requests in `opened`, from 1, get a 429, and its Retry-After.
    throttled: {} as Record<number, string>,
    childPageSize: 100,
    // Answers that wait: the root listing, and what is inside a folder. If the
    // latter resolves to something, that is the answer.
    holdList: undefined as Promise<unknown> | undefined,
    // Root listings asked for.
    lists: 0,
    // Fails the next root listing.
    failList: false,
    holdInside: {} as Record<string, Promise<unknown>>,
    // Requests for what is inside a folder: unanswered now, and the most ever.
    insideWaiting: 0,
    insidePeak: 0,
    pageSize: 50,
    writes: [] as string[],
    patch: {} as { status?: number; change?: Record<string, unknown> },
    move: {} as { status?: number; change?: Record<string, unknown> },
    // Runs after each successful write, before Outlook's answer leaves.
    written: () => {},
    gate: Promise.resolve(),
    // Writes are recorded on arrival, then wait here for their answer.
    hold(): () => void {
      let release = () => {};
      state.gate = new Promise<void>((resolve) => {
        release = () => resolve();
      });
      return release;
    },
  };
  await page
    .context()
    .route("https://graph.microsoft.com/**", async (route) => {
      const request = route.request();
      const url = new URL(request.url());
      const part = decodeURIComponent(url.pathname).replace("/v1.0/me", "");
      const reply = (json: unknown, status = 200, headers = {}) =>
        route.fulfill({
          json,
          status,
          headers: { "access-control-allow-origin": "*", ...headers },
        });
      const wanted = url.searchParams.get("$select")?.includes("changeKey");
      const inside = (id: string) =>
        state.folders.filter((f) => f.parentFolderId === id);
      const counted = (f: (typeof state.folders)[number]) => ({
        childFolderCount: inside(f.id).length,
        ...f,
      });
      if (part === "/mailFolders") {
        state.lists++;
        await state.holdList;
        if (state.failList) {
          state.failList = false;
          return reply({}, 500);
        }
        return reply({
          value: inside("root").map((f) => ({
            ...counted(f),
            ...state.listed[f.id],
          })),
        });
      }
      const parent = /^\/mailFolders\/([^/]+)\/childFolders$/.exec(part)?.[1];
      if (parent) {
        expect(request.method()).toBe("GET");
        expect(url.searchParams.get("includeHiddenFolders")).toBe("true");
        state.opened.push(parent);
        const retryAfter = state.throttled[state.opened.length];
        state.insidePeak = Math.max(state.insidePeak, ++state.insideWaiting);
        const instead = await state.holdInside[parent];
        // Before the answer leaves, as the page may ask again at once.
        state.insideWaiting--;
        if (retryAfter !== undefined)
          return reply({}, 429, {
            "Retry-After": retryAfter,
            "Access-Control-Expose-Headers": "Retry-After",
          });
        const answer = instead ?? state.inside[parent];
        if (typeof answer === "number") return reply({}, answer);
        if (answer) return reply(answer);
        const start = Number(url.searchParams.get("$skiptoken") ?? 0);
        const end = start + state.childPageSize;
        const list = inside(parent).map(counted);
        url.searchParams.set("$skiptoken", String(end));
        return reply({
          value: list.slice(start, end),
          ...(end < list.length ? { "@odata.nextLink": url.href } : {}),
        });
      }
      const name = /^\/mailFolders\/([^/]+)$/.exec(part)?.[1];
      if (name) {
        state.folderReads.push(name);
        // Well-known names work in any case.
        const role = name.toLowerCase();
        const id = roles.includes(role) ? "f-" + role : name;
        const answer =
          state.special[name] ??
          state.folders.filter((f) => f.id === id).map(counted)[0];
        if (typeof answer === "number") return reply({}, answer);
        return answer ? reply(answer) : reply({}, 404);
      }
      const scanned = /^\/mailFolders\/(f-[^/]+)\/messages$/.exec(part)?.[1];
      if (scanned && wanted) {
        expect(request.method()).toBe("GET");
        expect(request.headers().prefer).toContain('IdType="ImmutableId"');
        state.scans++;
        const start = Number(url.searchParams.get("$skiptoken") ?? 0);
        const end = start + state.pageSize;
        url.searchParams.set("$skiptoken", String(end));
        const inside = state.mails.filter((m) => m.parentFolderId === scanned);
        return reply({
          value: inside.slice(start, end),
          ...(end < inside.length ? { "@odata.nextLink": url.href } : {}),
        });
      }
      const [, id, move] =
        /^\/messages\/([^/]+?)(\/move)?$/.exec(part) ?? [];
      const found = state.mails.find((m) => m.id === id);
      if (request.method() === "GET") {
        if (!id || !wanted || id === "draft+1=") return route.fallback();
        return found ? reply(found) : reply({}, 404);
      }
      if (!found) return route.fallback();
      expect(request.headers().prefer).toContain('IdType="ImmutableId"');
      const body = request.postDataJSON();
      state.writes.push(
        request.method() + " " + id + " " + JSON.stringify(body),
      );
      await state.gate;
      const answer = move ? state.move : state.patch;
      if (answer.status) return reply({}, answer.status);
      Object.assign(
        found,
        move ? { parentFolderId: body.destinationId } : body,
        { changeKey: found.changeKey + "+" },
      );
      state.written();
      return reply({ ...found, ...answer.change }, move ? 201 : 200);
    });
  await enter(page, rules);
  return state;
}
async function enter(page: Page, rules?: unknown) {
  await login(page);
  // On a phone the folder rail is there but hidden.
  await expect(page.locator(".rail").getByText("Projects")).toBeAttached();
  if (rules)
    await page.evaluate(([k, v]) => sessionStorage.setItem(k, v), [
      key,
      JSON.stringify(rules),
    ] as const);
}
async function open(page: Page) {
  await button(page, "Rules").click();
  await expect(panel(page)).toBeVisible();
}
const preview = (page: Page) => button(page, "Preview").click();
async function apply(page: Page, count: number) {
  await page.bringToFront();
  page.once("dialog", (dialog) => dialog.accept());
  await button(page, `Apply to ${count} messages`).click();
}
const rows = (page: Page) => panel(page).locator(".rules-rows li");

test("a rule from an open message previews without writing, then marks before it moves", async ({
  page,
}, info) => {
  const state = await mailbox(page, [
    mail("a"),
    mail("other", { from: person("sam@example.test") }),
  ]);
  await page.getByText("Trip plans").first().click();
  await button(page, "Create rule").click();
  const editor = panel(page);
  await expect(editor.getByLabel("Value")).toHaveValue("maya@example.test");
  await editor.getByLabel("Read state").selectOption({ label: "Mark as read" });
  await editor.getByLabel("Move to").selectOption({ label: "Projects" });
  await page.screenshot({ path: info.outputPath("rule-editor.png") });
  await button(page, "Save rule").click();
  await preview(page);
  await expect(editor).toContainText("Checked 2 messages.");
  await expect(editor).toContainText("That is the whole folder.");
  await expect(rows(page)).toHaveCount(1);
  await expect(rows(page)).toContainText("Invoice a");
  await expect(rows(page)).toContainText("Mark as read");
  expect(state.writes).toEqual([]);

  // The risks are on the page and in the question, before anything is written.
  await expect(editor).toContainText("Closing or reloading it interrupts");
  await expect(editor).toContainText("can’t be undone");
  // Declining the confirmation is not a run.
  let question = "";
  page.once("dialog", (dialog) => {
    question = dialog.message();
    return dialog.dismiss();
  });
  await button(page, "Apply to 1 messages").click();
  expect(question).toContain("Closing or reloading it interrupts");
  expect(question).toContain("can’t be undone");
  await expect(button(page, "Apply to 1 messages")).toBeEnabled();
  expect(state.writes).toEqual([]);

  await apply(page, 1);
  await expect(editor).toContainText("Finished.");
  await expect(editor).toContainText("Applied: 1");
  await page.screenshot({ path: info.outputPath("rule-result.png") });
  expect(state.writes).toEqual([
    'PATCH a {"isRead":true}',
    'POST a {"destinationId":"f-Projects"}',
  ]);
  // One preview is good for one run.
  await expect(page.getByRole("button", { name: /^Apply to/ })).toHaveCount(0);
  expect(state.provider.unexpected).toEqual([]);
});

test("order, stop, exceptions, lookalikes, missing senders and drafts decide the preview", async ({
  page,
}) => {
  const from = (address: string) => ({ from: person(address) });
  const state = await mailbox(
    page,
    [
      mail("a", from("Bill@KITE.test")),
      mail("b", { ...from("bill@kite.test"), subject: "Invoice: Keep" }),
      // Kelvin sign, a longer domain and an invisible character are not kite.test.
      mail("c", { ...from("bill@\u212aite.test"), subject: "Hello" }),
      mail("d", { ...from("bill@kite.test.evil.test"), subject: "Hello" }),
      mail("e", { ...from("bill@ki\u200bte.test"), subject: "Hello" }),
      mail("f", { from: undefined }),
      mail("g", { isDraft: true }),
      mail("h", { subject: undefined }),
      // The next page repeats a message that moved down.
      mail("a", from("Bill@KITE.test")),
    ],
    [
      rule("first", {
        conditions: [{ field: "sender", op: "domain", value: "kite.test" }],
        exceptions: [{ field: "subject", op: "contains", value: "keep" }],
        actions: { flag: true },
        stop: true,
      }),
      rule("second", { actions: { move: "f-Projects" } }),
    ],
  );
  state.pageSize = 8;
  await open(page);
  await preview(page);
  await expect(panel(page)).toContainText("Checked 8 messages.");
  await expect(panel(page)).toContainText(
    "3 not matched, 0 already as the rules want, 1 drafts",
  );
  await expect(panel(page)).toContainText("2 messages are left alone because");
  await expect(rows(page)).toHaveCount(2);
  await expect(rows(page).nth(0)).toContainText("Invoice a");
  await expect(rows(page).nth(0)).toContainText("Flag");
  await expect(rows(page).nth(0)).not.toContainText("Move to");
  await expect(rows(page).nth(1)).toContainText("Invoice: Keep");
  await expect(rows(page).nth(1)).toContainText("Move to");

  // Changing the order discards the preview and changes the outcome.
  await button(page, "Move down").first().click();
  await expect(rows(page)).toHaveCount(0);
  await expect(page.getByRole("button", { name: /^Apply to/ })).toHaveCount(0);
  await preview(page);
  await expect(rows(page).nth(0)).toContainText("Flag");
  await expect(rows(page).nth(0)).toContainText("Move to");
  expect(state.writes).toEqual([]);
});

test("rules that disagree on a folder and messages already done are left alone", async ({
  page,
}) => {
  const state = await mailbox(
    page,
    [
      mail("both", { hasAttachments: true }),
      mail("done", {
        subject: "Report",
        isRead: true,
        toRecipients: [person("team@example.test")],
      }),
    ],
    [
      rule("one", { actions: { move: "f-Projects" } }),
      rule("two", {
        conditions: [{ field: "attachments", op: "equals", value: "yes" }],
        actions: { move: "f-archive" },
      }),
      rule("three", {
        mode: "any",
        conditions: [
          { field: "to", op: "equals", value: "TEAM@example.test" },
          { field: "subject", op: "equals", value: "nothing" },
        ],
        actions: { read: true },
      }),
    ],
  );
  await open(page);
  await preview(page);
  await expect(panel(page)).toContainText("to different folders");
  await expect(panel(page)).toContainText("1 already as the rules want");
  await expect(rows(page)).toHaveCount(0);

  // Turned-off rules never count.
  for (const box of await panel(page).getByRole("checkbox").all())
    await box.uncheck();
  await preview(page);
  await expect(panel(page)).toContainText(
    "No rule that is on uses this folder.",
  );
  expect(state.scans).toBe(1);
  page.once("dialog", (dialog) => dialog.accept());
  await button(page, "Delete rule").first().click();
  await expect(panel(page).getByRole("checkbox")).toHaveCount(2);
  expect(state.writes).toEqual([]);
});

test("messages that changed or disappeared after the preview are skipped", async ({
  page,
}) => {
  const state = await mailbox(
    page,
    [mail("same"), mail("edited"), mail("moved"), mail("gone")],
    [rule("r", { actions: { flag: true } })],
  );
  await open(page);
  await preview(page);
  await expect(rows(page)).toHaveCount(4);
  state.mails[1].changeKey = "newer";
  state.mails[2].parentFolderId = "f-archive";
  state.mails.pop();
  await apply(page, 4);
  await expect(panel(page)).toContainText("Applied: 1");
  await expect(panel(page)).toContainText("changed since the preview: 3");
  expect(state.writes).toEqual([
    'PATCH same {"flag":{"flagStatus":"flagged"}}',
  ]);
});

for (const [name, answer, kind, stop, writes] of [
  [
    "a lost move after a mark",
    { move: { status: 503 } },
    "Read state or flag changed, move uncertain: 1",
    "didn’t confirm",
    2,
  ],
  [
    "a refused move after a mark",
    { move: { status: 403 } },
    "Partly applied, not moved: 1",
    "didn’t confirm",
    2,
  ],
  [
    "a move that lands in another folder",
    { move: { change: { parentFolderId: "f-archive" } } },
    "move uncertain: 1",
    "didn’t confirm",
    2,
  ],
  [
    "a move that returns another message",
    { move: { change: { id: "copy" } } },
    "move uncertain: 1",
    "didn’t confirm",
    2,
  ],
  [
    "a mark that Outlook didn’t keep",
    { patch: { change: { isRead: false } } },
    "Uncertain, check in Outlook: 1",
    "didn’t confirm",
    1,
  ],
  [
    "a message that changed between the mark and the move",
    { patch: { change: { subject: "Other" } } },
    "Partly applied, not moved: 1",
    "something changed in Outlook",
    1,
  ],
  [
    "a throttled mark",
    { patch: { status: 429 } },
    "Refused by Outlook, not changed: 1",
    "limiting requests",
    1,
  ],
] as const)
  test(name + " stops the run without a retry", async ({ page }) => {
    const state = await mailbox(page, [mail("a"), mail("b")], [rule("r")]);
    Object.assign(state, answer);
    await open(page);
    await preview(page);
    await apply(page, 2);
    await expect(panel(page)).toContainText(kind);
    await expect(panel(page)).toContainText("Not attempted: 1");
    await expect(panel(page)).toContainText(stop);
    await expect(panel(page)).not.toContainText("Applied:");
    expect(state.writes).toHaveLength(writes);
    expect(state.writes.every((w) => w.includes(" a "))).toBeTruthy();
  });

test("Stop during a write finishes that message and starts no other", async ({
  page,
}) => {
  const state = await mailbox(
    page,
    [mail("a"), mail("b"), mail("c")],
    [rule("r")],
  );
  // True when the page asks the browser to confirm leaving.
  const guarded = () =>
    page.evaluate(
      () => !dispatchEvent(new Event("beforeunload", { cancelable: true })),
    );
  await open(page);
  await preview(page);
  expect(await guarded()).toBe(false);
  const release = state.hold();
  await apply(page, 3);
  await expect.poll(() => state.writes).toEqual(['PATCH a {"isRead":true}']);
  expect(await guarded()).toBe(true);
  await expect(button(page, "Close")).toBeDisabled();
  await expect(button(page, "Preview")).toBeDisabled();
  await button(page, "Stop after this message").click();
  await expect(button(page, "Stop after this message")).toBeDisabled();
  await expect(panel(page)).toContainText("Stopping after this message…");
  expect(state.writes).toHaveLength(1);
  release();
  await expect(panel(page)).toContainText("Stopped as you asked.");
  await expect(panel(page).locator(".rules-result li")).toHaveText([
    "Applied: 1",
    "Not attempted: 2",
  ]);
  expect(await guarded()).toBe(false);
  expect(state.writes).toEqual([
    'PATCH a {"isRead":true}',
    'POST a {"destinationId":"f-Projects"}',
  ]);
  expect(state.mails.slice(1)).toEqual([mail("b"), mail("c")]);
});

test("two tabs never apply rules at once and a run always frees the account", async ({
  page,
}) => {
  const rules = [rule("r", { actions: { flag: true } })];
  const state = await mailbox(
    page,
    [mail("a"), mail("b"), mail("c")],
    rules,
  );
  const other = await page.context().newPage();
  await enter(other, rules);
  const result = (tab: Page) => panel(tab).locator(".rules-result li");
  const flag = (id: string) =>
    `PATCH ${id} {"flag":{"flagStatus":"flagged"}}`;
  for (const tab of [page, other]) {
    await open(tab);
    await preview(tab);
    await expect(rows(tab)).toHaveCount(3);
  }

  // The first tab is mid-write when the second one tries the same preview.
  state.patch = { status: 503 };
  let release = state.hold();
  await apply(page, 3);
  await expect.poll(() => state.writes).toEqual([flag("a")]);
  await apply(other, 3);
  await expect(panel(other)).toContainText("Another tab is running rules");
  await expect(result(other)).toHaveText(["Not attempted: 3"]);
  expect(state.writes).toEqual([flag("a")]);
  release();
  await expect(result(page)).toHaveText([
    "Uncertain, check in Outlook: 1",
    "Not attempted: 2",
  ]);
  expect(state.writes).toEqual([flag("a")]);
  expect(state.mails).toEqual([mail("a"), mail("b"), mail("c")]);

  // The failed run let go. The turned-away tab needs a new preview.
  state.patch = {};
  await expect(
    other.getByRole("button", { name: /^Apply to/ }),
  ).toHaveCount(0);
  await preview(other);
  release = state.hold();
  await apply(other, 3);
  await expect.poll(() => state.writes).toEqual([flag("a"), flag("a")]);
  await button(other, "Stop after this message").click();
  release();
  await expect(result(other)).toHaveText(["Applied: 1", "Not attempted: 2"]);
  expect(state.mails.slice(1)).toEqual([mail("b"), mail("c")]);

  // So did the stopped run. Only what is left gets written.
  await preview(page);
  await apply(page, 2);
  await expect(result(page)).toHaveText(["Applied: 2"]);
  expect(state.writes).toEqual([
    flag("a"),
    flag("a"),
    flag("b"),
    flag("c"),
  ]);
  expect(state.provider.unexpected).toEqual([]);
});

type State = Awaited<ReturnType<typeof mailbox>>;
const change = (id: string, to: Record<string, string>) => (state: State) => {
  Object.assign(state.folders.find((f) => f.id === id)!, to);
};
for (const [name, act] of [
  ["deleted", change("f-Projects", { parentFolderId: "f-deleteditems" })],
  ["put in another folder", change("f-Projects", { parentFolderId: "f-x" })],
  ["renamed", change("f-Projects", { displayName: "Personal" })],
  [
    "removed for good",
    (state: State) => {
      state.folders = state.folders.filter((f) => f.id !== "f-Projects");
    },
  ],
] as const) {
  test(`a destination ${name} between two messages gets no more mail`, async ({
    page,
  }) => {
    const state = await mailbox(page, [mail("a"), mail("b")], [rule("r")]);
    state.written = () => {
      if (state.writes.length === 2) act(state);
    };
    await open(page);
    await preview(page);
    await apply(page, 2);
    await expect(panel(page)).toContainText("something changed in Outlook");
    await expect(panel(page).locator(".rules-result li")).toHaveText([
      "Applied: 1",
      "Not attempted: 1",
    ]);
    expect(state.writes).toHaveLength(2);
    expect(state.mails[1]).toEqual(mail("b"));
  });
  test(`a destination ${name} after the mark leaves the message in place`, async ({
    page,
  }) => {
    const state = await mailbox(page, [mail("a"), mail("b")], [rule("r")]);
    state.written = () => act(state);
    await open(page);
    await preview(page);
    await apply(page, 2);
    await expect(panel(page)).toContainText("something changed in Outlook");
    await expect(panel(page).locator(".rules-result li")).toHaveText([
      "Partly applied, not moved: 1",
      "Not attempted: 1",
    ]);
    expect(state.writes).toEqual(['PATCH a {"isRead":true}']);
    expect(state.mails[0].parentFolderId).toBe("f-inbox");
    expect(state.mails[1]).toEqual(mail("b"));
  });
}

test("preview names come from Outlook, and a renamed folder ends the run", async ({
  page,
}) => {
  const here = { parentFolderId: "f-Clients" };
  const state = await mailbox(
    page,
    [mail("a", here), mail("b", here)],
    [rule("r", { folder: "f-Clients", actions: { move: "f-Projects" } })],
  );
  // Bareed still holds the old names when the preview starts.
  change("f-Clients", { displayName: "Customers" })(state);
  change("f-Projects", { displayName: "Personal" })(state);
  await open(page);
  await expect(panel(page)).toContainText("Projects");
  const choose = () =>
    panel(page).getByLabel("Folder to check").selectOption("f-Clients");
  await choose();
  await preview(page);
  await expect(
    panel(page).getByRole("heading", { name: "Customers" }),
  ).toBeVisible();
  await expect(rows(page).first()).toContainText("Personal");
  await expect(panel(page)).not.toContainText("Projects");
  await expect(panel(page)).not.toContainText("Clients");
  let question = "";
  page.once("dialog", (dialog) => {
    question = dialog.message();
    return dialog.dismiss();
  });
  await button(page, "Apply to 2 messages").click();
  expect(question).toContain("Customers");
  expect(question).not.toContain("Clients");

  // Renamed again after the preview: nothing starts.
  change("f-Projects", { displayName: "Other" })(state);
  await apply(page, 2);
  await expect(panel(page)).toContainText("something changed in Outlook");
  await expect(panel(page)).toContainText("Not attempted: 2");
  await expect(rows(page).first()).toContainText("Personal");
  expect(state.writes).toEqual([]);

  // The source renamed between two messages.
  await choose();
  await preview(page);
  await expect(rows(page).first()).toContainText("Other");
  state.written = () => change("f-Clients", { displayName: "Gone" })(state);
  await apply(page, 2);
  await expect(panel(page).locator(".rules-result li")).toHaveText([
    "Applied: 1",
    "Not attempted: 1",
  ]);
  expect(state.writes).toEqual(['POST a {"destinationId":"f-Projects"}']);
});

const label64 = "a".repeat(64) + ".test";
const badAddresses = [
  "bill@" + label64,
  "bill@kite." + label64,
  // 32 letters, 64 bytes.
  "bill@" + "é".repeat(32) + ".test",
  " ",
  "@kite.test",
  "bad@@kite.test",
  "bill@",
  "bill@kite..test",
  "bill @kite.test",
  "kite.test",
  ".bill@kite.test",
  "bill..smith@kite.test",
  "bill.@kite.test",
  "bill@.kite.test",
  "bill@kite.test.",
  "bill@-kite.test",
  "b".repeat(65) + "@kite.test",
];
const invoices = [{ field: "subject", op: "contains", value: "invoice" }];
for (const field of ["sender", "to"])
  for (const use of ["condition", "exception"])
    test(`malformed addresses leave a ${field} ${use} undecided`, async ({
      page,
    }) => {
      const check = { field, op: "domain", value: "kite.test" };
      const sent = (...list: string[]) =>
        field === "sender"
          ? { from: person(list[0]) }
          : { toRecipients: list.map(person) };
      const state = await mailbox(
        page,
        [
          ...badAddresses.map((bad, i) => mail("bad" + i, sent(bad))),
          // A good recipient doesn't vouch for a malformed one beside it.
          ...(field === "to"
            ? [
                mail("mixed1", sent("bill@kite.test", "bad@@kite.test")),
                mail("mixed2", sent("sam@example.test", "@kite.test")),
                mail(
                  "mixed3",
                  sent("sam@example.test", "bill..smith@example.test"),
                ),
                mail("mixed4", sent("sam@example.test", "bill@" + label64)),
              ]
            : []),
          mail("inside", sent("bill@kite.test")),
          mail("outside", sent("sam@example.test")),
        ],
        [
          use === "condition"
            ? rule("r", { conditions: [check] })
            : rule("r", { conditions: invoices, exceptions: [check] }),
        ],
      );
      await open(page);
      await preview(page);
      await expect(panel(page)).toContainText(
        `${badAddresses.length + (field === "to" ? 4 : 0)} messages are left alone because Outlook`,
      );
      await expect(panel(page)).toContainText("1 not matched");
      await expect(rows(page)).toHaveCount(1);
      await expect(rows(page)).toContainText(
        use === "condition" ? "Invoice inside" : "Invoice outside",
      );
      expect(state.writes).toEqual([]);
    });

test("the editor and saved rules refuse malformed addresses", async ({
  page,
}) => {
  await mailbox(page, [mail("a")]);
  const stored = () => page.evaluate((k) => sessionStorage.getItem(k), key);
  await open(page);
  await button(page, "New rule").click();
  await panel(page).getByLabel("Rule name").fill("Kite");
  await panel(page).getByLabel("Flag").selectOption({ label: "Flag" });
  for (const bad of badAddresses) {
    await panel(page).getByLabel("Value").fill(bad);
    await button(page, "Save rule").click();
    await expect(panel(page).getByRole("alert")).toContainText("full address");
  }
  expect(await stored()).toBeNull();
  await panel(page).getByLabel("Value").fill("bill.smith@kite.test");
  await button(page, "Save rule").click();
  await expect(panel(page).getByRole("checkbox")).toBeChecked();
  const saved = (await stored())!;
  expect(saved).toContain("bill.smith@kite.test");
  await button(page, "Close").click();
  await page.evaluate(
    ([k, v]) => sessionStorage.setItem(k, v),
    [key, saved.replace("bill.smith", "bill..smith")] as const,
  );
  await open(page);
  await expect(panel(page).getByRole("alert")).toContainText("can’t be read");
  await expect(panel(page).getByRole("checkbox")).toHaveCount(0);
});

test("a domain label may hold 63 bytes and no more, in rules and in mail", async ({
  page,
}) => {
  const label63 = "a".repeat(63) + ".test";
  const state = await mailbox(page, [
    mail("in", { from: person("bill@" + label63) }),
    mail("over", { from: person("bill@" + label64) }),
  ]);
  await open(page);
  await button(page, "New rule").click();
  const editor = panel(page);
  await editor.getByLabel("Rule name").fill("Label");
  await editor.getByLabel("Flag").selectOption({ label: "Flag" });
  await editor.getByLabel("How").selectOption({ label: "is at domain" });
  await editor.getByLabel("Value").fill(label64);
  await button(page, "Save rule").click();
  await expect(editor.getByRole("alert")).toContainText("full address");
  await editor.getByLabel("Value").fill(label63);
  await button(page, "Save rule").click();
  await preview(page);
  await expect(rows(page)).toHaveCount(1);
  await expect(rows(page)).toContainText("Invoice in");
  await expect(editor).toContainText("1 messages are left alone because");
  expect(state.writes).toEqual([]);
});

for (const [name, answer, results, writes] of [
  ["finished", {}, ["Applied: 2"], 4],
  [
    "partial",
    { move: { status: 403 } },
    ["Partly applied, not moved: 1", "Not attempted: 1"],
    2,
  ],
  [
    "uncertain",
    { move: { status: 503 } },
    ["Read state or flag changed, move uncertain: 1", "Not attempted: 1"],
    2,
  ],
] as const)
  test(`a ${name} result outlives a folder list that goes wrong`, async ({
    page,
  }) => {
    const state = await mailbox(page, [mail("a"), mail("b")], [rule("r")]);
    Object.assign(state, answer);
    // After the first mark, Deleted Items comes back without an ID.
    state.written = () => {
      state.special.deleteditems = { displayName: "deleteditems" };
    };
    await open(page);
    await preview(page);
    await apply(page, 2);
    // The refresh after the run has arrived once this shows.
    await expect(panel(page).getByRole("alert")).toContainText(
      "Rules need your Outlook folders",
    );
    await expect(panel(page).locator(".rules-result li")).toHaveText([
      ...results,
    ]);
    await expect(rows(page)).toHaveCount(2);
    await expect(rows(page).first()).toContainText("Projects");
    await expect(
      panel(page).getByRole("heading", { name: "Inbox" }),
    ).toBeVisible();
    await expect(button(page, "Preview")).toHaveCount(0);
    await expect(page.getByRole("button", { name: /^Apply to/ })).toHaveCount(
      0,
    );
    expect(state.writes).toHaveLength(writes);
  });

// Every rule carries several long conditions, as a real limit would.
const long = (values: string[]) =>
  Array.from({ length: 100 }, (_, i) =>
    rule("r" + i, {
      enabled: false,
      conditions: values.map((value) => ({
        field: "subject",
        op: "contains",
        value,
      })),
    }),
  );
async function download(page: Page) {
  const saving = page.waitForEvent("download");
  await button(page, "Export").click();
  return (await saving).path();
}

test("a large export comes back byte for byte after its rules are gone", async ({
  page,
}) => {
  await mailbox(
    page,
    [],
    long([
      ..."abcde".split("").map((c) => c.repeat(500)),
      // Two to six bytes a character once written.
      'é漢🙂"\\\n\u0001'.repeat(20) + "end",
    ]),
  );
  await open(page);
  const path = await download(page);
  const first = await readFile(path);
  expect(first.length).toBeGreaterThan(256 * 1024);
  await button(page, "Close").click();
  await page.evaluate((k) => sessionStorage.removeItem(k), key);
  await open(page);
  await expect(panel(page).getByRole("checkbox")).toHaveCount(0);
  await panel(page).locator('input[type="file"]').setInputFiles({
    name: "rules.json",
    mimeType: "application/json",
    buffer: first,
  });
  await expect(panel(page)).toContainText("Imported 100 rules.");
  await expect(panel(page).locator(".rules-rejected")).toHaveCount(0);
  expect((await readFile(await download(page))).equals(first)).toBe(true);
});

const cap = 512 * 1024;
// What the limit counts: the exported rules, all off, without folder IDs.
const counted = (rules: Rule[]) =>
  Buffer.byteLength(
    JSON.stringify({
      format: "bareed-rules",
      version: 1,
      folders: {},
      templates: {},
      rules: rules.map(({ id: _, ...rest }) => ({
        ...rest,
        enabled: false,
        folder: "",
        actions: [{ type: "mark read" }, { type: "move", value: "" }],
      })),
    }),
  );
// 100 rules that are on, lengthened by their names to one exact size.
function sized(target: number) {
  const rules = long([
    'é漢🙂"\\\n\u0001'.repeat(20) + "end",
    ..."abcdefgh".split("").map((c) => c.repeat(500)),
  ]);
  let left = target - counted(rules);
  for (const r of rules) {
    const more = Math.min(left, 290);
    r.name += "n".repeat(more);
    r.enabled = true;
    left -= more;
  }
  expect(left).toBe(0);
  expect(counted(rules)).toBe(target);
  return rules;
}

test("a full list that is on restores into a mailbox with longer folder IDs", async ({
  page,
}) => {
  const rules = sized(cap);
  const state = await mailbox(page, [], rules);
  await open(page);
  const first = await readFile(await download(page));
  await button(page, "Close").click();
  await page.evaluate((k) => sessionStorage.removeItem(k), key);
  // The same folder name under another, much longer ID.
  const id = "f-Projects-" + "x".repeat(150);
  change("f-Projects", { id })(state);
  await open(page);
  await panel(page).locator('input[type="file"]').setInputFiles({
    name: "rules.json",
    mimeType: "application/json",
    buffer: first,
  });
  await expect(panel(page)).toContainText("Imported 100 rules.");
  await expect(panel(page).locator(".rules-rejected")).toHaveCount(0);
  const again = JSON.parse(await readFile(await download(page), "utf8"));
  const expected = JSON.parse(first.toString("utf8"));
  expect(again.rules).toEqual(
    expected.rules.map((r: object) => ({
      ...r,
      enabled: false,
      actions: [{ type: "mark read" }, { type: "move", value: id }],
    })),
  );
});

test("one byte over the limit is neither exported nor imported", async ({
  page,
}) => {
  const rules = sized(cap + 1);
  await mailbox(page, [], rules);
  await open(page);
  await button(page, "Export").click();
  await expect(panel(page).getByRole("alert")).toContainText(
    "no file was made",
  );
  await button(page, "Close").click();
  await page.evaluate((k) => sessionStorage.removeItem(k), key);
  await open(page);
  await panel(page)
    .locator('input[type="file"]')
    .setInputFiles({
      name: "rules.json",
      mimeType: "application/json",
      buffer: Buffer.from(
        JSON.stringify({
          format: "bareed-rules",
          version: 1,
          rules: rules.map(({ id: _, ...rest }) => ({
            ...rest,
            actions: [
              { type: "mark read" },
              { type: "move", value: "f-Projects" },
            ],
          })),
        }),
      ),
    });
  await expect(panel(page).getByRole("alert")).toContainText(
    "There’s no room",
  );
  expect(
    await page.evaluate((k) => sessionStorage.getItem(k), key),
  ).toBeNull();
});

for (const [name, act, result] of [
  ["renamed", change("f-Projects", { displayName: "Personal" }), "rejected"],
  [
    "put inside another folder",
    change("f-Projects", { parentFolderId: "f-Clients" }),
    "rejected",
  ],
  [
    "unreadable just now",
    (state: State) => {
      state.folders = state.folders.filter((f) => f.id !== "f-Projects");
      state.special["f-Projects"] = 500;
    },
    "failed",
  ],
  [
    "not in this mailbox",
    (state: State) => {
      state.folders = state.folders.filter((f) => f.id !== "f-Projects");
    },
    "imported",
  ],
] as const)
  test(`import handles an exported folder that is ${name} while another has its name`, async ({
    page,
  }) => {
    const state = await mailbox(page, [], [rule("r")]);
    await open(page);
    const buffer = await readFile(await download(page));
    await button(page, "Close").click();
    await page.evaluate((k) => sessionStorage.removeItem(k), key);
    act(state);
    state.folders.push({
      id: "f-New",
      displayName: "Projects",
      parentFolderId: "root",
      unreadItemCount: 0,
      isHidden: false,
    });
    await open(page);
    await panel(page)
      .locator('input[type="file"]')
      .setInputFiles({ name: "r.json", mimeType: "application/json", buffer });
    const stored = () => page.evaluate((k) => sessionStorage.getItem(k), key);
    if (result === "imported") {
      await expect(panel(page)).toContainText("Imported 1 rules.");
      expect(await stored()).toContain('"move":"f-New"');
      return;
    }
    if (result === "rejected")
      await expect(panel(page).locator(".rules-rejected li")).toHaveText([
        "Rule r",
      ]);
    else
      await expect(panel(page).getByRole("alert")).toContainText(
        "Couldn’t check your Outlook folders",
      );
    expect(await stored()).toBeNull();
    expect(state.writes).toEqual([]);
  });

// As src/server_rules/to_local/interchange.rs writes an IMAP account's rules:
// folder IDs are the server's own folder names.
const imapFile = (
  inbox: string,
  record: Record<string, unknown> = { name: inbox, role: "inbox" },
) => ({
  name: "r.json",
  mimeType: "application/json",
  buffer: Buffer.from(
    JSON.stringify({
      folders: {
        Archive: { name: "Archive", role: "archive" },
        Projects: { name: "Projects", role: "" },
        [inbox]: record,
      },
      format: "bareed-rules",
      rules: [
        ["Invoices", "Archive"],
        ["Plans", "Projects"],
      ].map(([name, target]) => ({
        actions: [{ type: "mark read" }, { type: "move", value: target }],
        conditions: [
          { field: "sender", op: "domain", value: "kite.test" },
          { field: "subject", op: "contains", value: name },
        ],
        enabled: true,
        exceptions: [{ field: "attachments", op: "equals", value: "yes" }],
        folder: inbox,
        mode: "all",
        name,
        stop: true,
      })),
      templates: {},
      version: 1,
    }),
  ),
});

test("desktop IMAP rules find Inbox and Archive by their names and roles", async ({
  page,
}) => {
  const state = await mailbox(page, [mail("a")]);
  await open(page);
  const names = ["INBOX", "inbox", "Inbox"];
  for (const [i, inbox] of names.entries()) {
    await panel(page)
      .locator('input[type="file"]')
      .setInputFiles(imapFile(inbox));
    await expect(panel(page).getByRole("checkbox")).toHaveCount(2 * (i + 1));
    await expect(panel(page)).toContainText("Imported 2 rules.");
    await expect(panel(page).locator(".rules-rejected")).toHaveCount(0);
  }
  const saved = JSON.parse(
    (await page.evaluate((k) => sessionStorage.getItem(k), key))!,
  );
  expect(
    saved.map((r: Rule) => [r.name, r.enabled, r.folder, r.actions]),
  ).toEqual(
    names.flatMap(() => [
      ["Invoices", false, "f-inbox", { read: true, move: "f-archive" }],
      ["Plans", false, "f-inbox", { read: true, move: "f-Projects" }],
    ]),
  );
  expect(state.folderReads).toContain("INBOX");
  expect(state.writes).toEqual([]);
});

const inboxNow = {
  id: "f-inbox",
  displayName: "inbox",
  parentFolderId: "root",
};
for (const [name, id, role, answer] of [
  ["a well-known name with another role", "INBOX", "archive", undefined],
  ["a well-known name this mailbox lacks", "archive", "inbox", 404],
  // The role matches a listed folder, but Outlook doesn't confirm the name.
  ["an Inbox name Outlook doesn't find", "INBOX", "inbox", 404],
  ["an Inbox name Outlook calls invalid", "INBOX", "inbox", 400],
  ["an Archive name Outlook doesn't find", "Archive", "archive", 404],
  ["an Archive name Outlook calls invalid", "Archive", "archive", 400],
  // Names with no role here can't borrow the one in the file.
  ["a missing root with Inbox's role", "msgfolderroot", "inbox", 404],
  ["an invalid root with Inbox's role", "msgfolderroot", "inbox", 400],
  ["a missing root with Archive's role", "MsgFolderRoot", "archive", 404],
  ["an invalid root with Archive's role", "MsgFolderRoot", "archive", 400],
  ["a missing Clutter with Inbox's role", "Clutter", "inbox", 404],
  ["an invalid Clutter with Inbox's role", "Clutter", "inbox", 400],
  ["a well-known name without a role", "INBOX", "", undefined],
  ["another folder's well-known name", "deleteditems", "inbox", undefined],
  ["an opaque ID that answers as Inbox", "AQMkADold", "inbox", inboxNow],
  [
    "an Inbox answer without an ID",
    "INBOX",
    "inbox",
    { ...inboxNow, id: undefined },
  ],
  [
    "an Inbox answer with an unknown ID",
    "INBOX",
    "inbox",
    { ...inboxNow, id: "f-other" },
  ],
  [
    "an Inbox answer that only repeats the name",
    "INBOX",
    "inbox",
    { ...inboxNow, id: "INBOX" },
  ],
  [
    "an Inbox answer with another folder name",
    "INBOX",
    "inbox",
    { ...inboxNow, displayName: "Projects" },
  ],
  [
    "an Inbox answer from another place",
    "INBOX",
    "inbox",
    { ...inboxNow, parentFolderId: "f-deleteditems" },
  ],
] as const)
  test(`import refuses ${name}`, async ({ page }) => {
    const state = await mailbox(page, [mail("a")]);
    if (answer) state.special[id] = answer;
    await open(page);
    await panel(page)
      .locator('input[type="file"]')
      .setInputFiles(imapFile(id, { name: id, role }));
    await expect(panel(page).locator(".rules-rejected li")).toHaveText([
      "Invoices",
      "Plans",
    ]);
    expect(
      await page.evaluate((k) => sessionStorage.getItem(k), key),
    ).toBeNull();
    expect(state.writes).toEqual([]);
  });

test("100 rules with 200 different folders restore into another mailbox", async ({
  page,
}) => {
  // As long as Outlook's own IDs.
  const idOf = (box: string, kind: string, i: number) =>
    `f-${box}-${kind}-${i}-`.padEnd(150, "x");
  const boxed = (box: string) =>
    Array.from({ length: 100 }, (_, i) =>
      ["source", "target"].map((kind) => ({
        id: idOf(box, kind, i),
        displayName: `${kind} ${i} مجلد`,
        parentFolderId: "root",
        unreadItemCount: 0,
        isHidden: false,
      })),
    ).flat();
  const rules = Array.from({ length: 100 }, (_, i) =>
    rule("r" + i, {
      folder: idOf("old", "source", i),
      actions: { move: idOf("old", "target", i) },
    }),
  );
  const state = await mailbox(page, [], rules);
  const standard = state.folders;
  state.folders = [...standard, ...boxed("old")];
  await button(page, "Refresh").click();
  await expect(
    page.locator(".rail").getByText("target 99 مجلد"),
  ).toBeAttached();
  await open(page);
  const buffer = await readFile(await download(page));
  expect(Object.keys(JSON.parse(buffer.toString("utf8")).folders)).toHaveLength(
    200,
  );
  await button(page, "Close").click();
  await page.evaluate((k) => sessionStorage.removeItem(k), key);

  state.folders = [...standard, ...boxed("new")];
  state.folderReads = [];
  await open(page);
  await panel(page)
    .locator('input[type="file"]')
    .setInputFiles({ name: "r.json", mimeType: "application/json", buffer });
  // 200 small reads, a few at a time.
  await expect(panel(page)).toContainText("Imported 100 rules.", {
    timeout: 20000,
  });
  await expect(panel(page).locator(".rules-rejected")).toHaveCount(0);
  const reads = state.folderReads.filter((name) => name.startsWith("f-old-"));
  expect(reads).toHaveLength(200);
  expect(new Set(reads).size).toBe(200);
  const saved = JSON.parse(
    (await page.evaluate((k) => sessionStorage.getItem(k), key))!,
  );
  expect(saved.map((r: Rule) => [r.folder, r.actions])).toEqual(
    rules.map((_, i) => [
      idOf("new", "source", i),
      { move: idOf("new", "target", i) },
    ]),
  );
  expect(state.writes).toEqual([]);
});

test("a list too large to restore is never saved or exported", async ({
  page,
}) => {
  // 200,000 characters, but 600,000 bytes.
  const rules = long(Array(4).fill("漢".repeat(500)));
  rules[0].enabled = true;
  await mailbox(page, [], rules);
  await open(page);
  await button(page, "Export").click();
  await expect(panel(page).getByRole("alert")).toContainText(
    "no file was made",
  );
  // Such a list can be turned off and deleted from, but not on or reordered.
  const boxes = panel(page).getByRole("checkbox");
  await boxes.first().click();
  await expect(boxes.first()).not.toBeChecked();
  await expect(panel(page).getByRole("alert")).toHaveCount(0);
  const before = await page.evaluate((k) => sessionStorage.getItem(k), key);
  for (const act of [
    () => boxes.first().click(),
    () => button(page, "Move down").first().click(),
  ]) {
    await act();
    await expect(panel(page).getByRole("alert")).toContainText(
      "Nothing was saved",
    );
    await expect(boxes.first()).not.toBeChecked();
    expect(await page.evaluate((k) => sessionStorage.getItem(k), key)).toBe(
      before,
    );
  }
  page.once("dialog", (dialog) => dialog.accept());
  await button(page, "Delete rule").first().click();
  await expect(boxes).toHaveCount(99);
  await button(page, "Close").click();

  // The same rules from a file are refused whole.
  await page.evaluate((k) => sessionStorage.removeItem(k), key);
  await open(page);
  const upload = (buffer: Buffer) =>
    panel(page)
      .locator('input[type="file"]')
      .setInputFiles({ name: "r.json", mimeType: "application/json", buffer });
  const file = {
    format: "bareed-rules",
    version: 1,
    rules: rules.map(({ id: _, ...rest }) => ({
      ...rest,
      actions: [{ type: "mark read" }],
    })),
  };
  await upload(Buffer.from(JSON.stringify(file)));
  await expect(panel(page).getByRole("alert")).toContainText(
    "There’s no room",
  );
  await upload(Buffer.alloc(1024 * 1024 + 1, " "));
  await expect(panel(page).getByRole("alert")).toContainText("isn’t a Bareed");
  expect(
    await page.evaluate((k) => sessionStorage.getItem(k), key),
  ).toBeNull();
});

for (const [name, answer] of [
  ["no ID", { displayName: "deleteditems", parentFolderId: "root" }],
  [
    "the ID of another special folder",
    { id: "f-outbox", displayName: "deleteditems", parentFolderId: "root" },
  ],
] as const)
  test(`Deleted Items with ${name} turns rules off`, async ({ page }) => {
    const state = await mailbox(page, [mail("a")], [rule("r")]);
    await open(page);
    // It goes wrong after the mailbox loaded: the preview must notice.
    state.special.deleteditems = answer;
    await preview(page);
    const alert = panel(page).getByRole("alert");
    await expect(alert).toContainText("Rules need your Outlook folders");
    await expect(rows(page)).toHaveCount(0);
    await expect(panel(page).getByRole("combobox")).toHaveCount(0);
    expect(state.scans).toBe(0);
    // And from the start, when the mailbox loads that way.
    await button(page, "Close").click();
    await page.reload();
    await expect(page.getByText("Trip plans").first()).toBeVisible();
    await expect(page.locator(".rail").getByText("Projects")).toBeAttached();
    await open(page);
    await expect(alert).toContainText("Rules need your Outlook folders");
    await expect(panel(page).getByRole("combobox")).toHaveCount(0);
    expect(state.writes).toEqual([]);
  });

for (const [name, role, answer] of [
  [
    "Deleted Items' own name as its ID",
    "deleteditems",
    { id: "deleteditems", displayName: "deleteditems", parentFolderId: "root" },
  ],
  [
    "a well-known name as Archive's ID",
    "archive",
    { id: "Archive", displayName: "archive", parentFolderId: "root" },
  ],
  [
    "a name instead of Junk Email's ID",
    "junkemail",
    { id: "Junk Email", displayName: "junkemail", parentFolderId: "root" },
  ],
  [
    "a well-known name as the root's ID",
    "inbox",
    { id: "f-inbox", displayName: "inbox", parentFolderId: "msgfolderroot" },
  ],
] as const)
  test(`${name} stops import, preview and a confirmed run`, async ({
    page,
  }) => {
    const state = await mailbox(page, [mail("a")], [rule("r")]);
    const stored = () => page.evaluate((k) => sessionStorage.getItem(k), key);
    const before = await stored();
    const noFolders = panel(page).getByText("Rules need your Outlook folders");
    // The listing still holds every real folder under its own ID.
    const recover = async () => {
      delete state.special[role];
      await button(page, "Close").click();
      await button(page, "Refresh").click();
      // The malformed copy leaves the list, which moves the button below it.
      await expect(page.locator(".folder-list li")).toHaveCount(
        state.folders.length,
      );
      await open(page);
      await expect(button(page, "Preview")).toBeVisible();
    };
    await open(page);
    state.special[role] = answer;
    const real = role === "inbox" ? "deleteditems" : role;
    await panel(page)
      .locator('input[type="file"]')
      .setInputFiles({
        name: "r.json",
        mimeType: "application/json",
        buffer: Buffer.from(
          JSON.stringify({
            format: "bareed-rules",
            version: 1,
            folders: {
              "f-inbox": { name: "inbox", role: "inbox" },
              ["f-" + real]: { name: real, role: "" },
            },
            templates: {},
            rules: [
              {
                name: "Sneaky",
                folder: "f-inbox",
                conditions: [
                  { field: "subject", op: "contains", value: "invoice" },
                ],
                actions: [{ type: "move", value: "f-" + real }],
              },
            ],
          }),
        ),
      });
    await expect(noFolders).toBeVisible();
    expect(await stored()).toBe(before);

    await recover();
    state.special[role] = answer;
    await preview(page);
    await expect(noFolders).toBeVisible();
    await expect(rows(page)).toHaveCount(0);
    expect(state.scans).toBe(0);

    await recover();
    await preview(page);
    await expect(rows(page)).toHaveCount(1);
    state.special[role] = answer;
    await apply(page, 1);
    await expect(panel(page)).toContainText("Stopped because something changed");
    await expect(panel(page)).toContainText("Not attempted: 1");
    expect(state.writes).toEqual([]);
  });

for (const [language, text] of [
  [
    "English",
    {
      archive: "Archive",
      standard: "(standard folder)",
      custom: "(custom folder)",
      rules: "Rules",
      edit: "Edit rule",
      cancel: "Cancel",
      moveTo: "Move to",
      runFolder: "Folder to check",
      preview: "Preview",
      apply: /^Apply to/,
    },
  ],
  [
    "Arabic",
    {
      archive: "الأرشيف",
      standard: "(مجلد أساسي)",
      custom: "(مجلد مخصص)",
      rules: "القواعد",
      edit: "تعديل القاعدة",
      cancel: "إلغاء",
      moveTo: "نقل إلى",
      runFolder: "المجلد المراد فحصه",
      preview: "معاينة",
      apply: /^تطبيق على/,
    },
  ],
] as const)
  test(`a folder named like the translated Archive stays distinct in ${language}`, async ({
    page,
  }) => {
    const { archive, standard, custom } = text;
    const state = await mailbox(
      page,
      [mail("a", { parentFolderId: "f-Custom" })],
      [rule("r", { folder: "f-Custom", actions: { move: "f-archive" } })],
    );
    state.folders.find((f) => f.id === "f-archive")!.displayName = "Archiv";
    for (const [id, displayName] of [
      ["f-Custom", archive],
      // Names that imitate the marks, and two that look the same.
      ["f-Fake1", `${archive} ${standard}`],
      ["f-Fake2", `${archive} ${custom}`],
      ["f-Twin1", "Twin"],
      ["f-Twin2", "\uff34win\u200b"],
    ])
      state.folders.push({
        id,
        displayName,
        parentFolderId: "root",
        unreadItemCount: 0,
        isHidden: false,
      });
    await button(page, "Refresh").click();
    await expect(
      page.locator(".rail").getByText("Twin", { exact: true }),
    ).toBeAttached();
    if (language === "Arabic") await button(page, "العربية").click();
    await button(page, text.rules).click();
    const dialog = page.getByRole("dialog", { name: text.rules, exact: true });
    const expected = {
      "f-archive": `${archive} ${standard}`,
      "f-Custom": `${archive} ${custom}`,
      "f-Fake1": `${held(`${archive} ${standard}`, language)} ${custom}`,
      "f-Fake2": `${held(`${archive} ${custom}`, language)} ${custom}`,
    };
    const choices = async (label: string) => {
      // Not exact: the options are part of the label's text.
      const select = dialog.getByLabel(label);
      await expect(select).toBeVisible();
      const options = await select
        .locator("option")
        .evaluateAll((list) =>
          list.map((o) => [(o as HTMLOptionElement).value, o.textContent ?? ""]),
        );
      const names = options.map(([, name]) => name);
      expect(new Set(names).size).toBe(names.length);
      expect(Object.fromEntries(options)).toMatchObject(expected);
      expect(options.filter(([id]) => id.startsWith("f-Twin"))).toEqual([]);
    };
    await choices(text.runFolder);
    const summary = dialog.locator(".rule-summary");
    await expect(summary).toContainText(expected["f-Custom"]);
    await expect(summary).toContainText(expected["f-archive"]);
    await button(page, text.edit).click();
    await choices(text.moveTo);
    await button(page, text.cancel).click();

    await dialog.getByLabel(text.runFolder).selectOption("f-Custom");
    await button(page, text.preview).click();
    await expect(dialog.locator(".rules-preview h3")).toHaveText(
      expected["f-Custom"],
    );
    await expect(dialog.locator(".rules-rows li")).toContainText(
      expected["f-archive"],
    );
    let question = "";
    page.once("dialog", (d) => {
      question = d.message();
      return d.dismiss();
    });
    await dialog.getByRole("button", { name: text.apply }).click();
    expect(question).toContain(expected["f-Custom"]);
    expect(state.writes).toEqual([]);
  });

for (const [language, text] of [
  [
    "English",
    {
      noMove: "Don’t move",
      missing: "(folder not found)",
      custom: "(custom folder)",
      rules: "Rules",
      edit: "Edit rule",
      cancel: "Cancel",
      enabled: "On",
      moveTo: "Move to",
      runFolder: "Folder to check",
      preview: "Preview",
      unavailable: "A rule uses a folder that isn’t available.",
      apply: /^Apply to/,
      finished: "Finished.",
    },
  ],
  [
    "Arabic",
    {
      noMove: "عدم النقل",
      missing: "(المجلد غير موجود)",
      custom: "(مجلد مخصص)",
      rules: "القواعد",
      edit: "تعديل القاعدة",
      cancel: "إلغاء",
      enabled: "مفعّلة",
      moveTo: "نقل إلى",
      runFolder: "المجلد المراد فحصه",
      preview: "معاينة",
      unavailable: "تستخدم إحدى القواعد مجلدًا غير متاح.",
      apply: /^تطبيق على/,
      finished: "اكتمل التطبيق.",
    },
  ],
] as const)
  test(`no folder passes for a placeholder, a blank or another folder in ${language}`, async ({
    page,
  }) => {
    const source = { folder: "f-Lost" };
    const state = await mailbox(
      page,
      [mail("a", { parentFolderId: "f-Lost" })],
      [
        rule("blank", { ...source, actions: { move: "f-Hidden1" } }),
        rule("twin", { ...source, actions: { move: "f-Alef2" } }),
        rule("real", { ...source, actions: { move: "f-Stay" } }),
        rule("gone", {
          ...source,
          enabled: false,
          actions: { move: "f-Gone" },
        }),
      ],
    );
    const offered = {
      // Hidden characters in the name don't get it past the reserved text.
      "f-Stay": text.noMove.replace(" ", " \u200b"),
      "f-Lost": text.missing,
      "f-Arabic": "إجازة أحمد",
      "f-Marks": "مُهِمّ",
      "f-Joiner": "می\u200cخواهم",
      "f-Directed": "\u200fتقرير\u061c 2\u200e",
    };
    const refused = {
      "f-Hidden1": "\u200b",
      "f-Hidden2": "\u3164\u2060",
      "f-Hidden3": "\u2800",
      "f-Space": "\u00a0",
      "f-Mark": "\u200b\u0654",
      // Alef with hamza, whole and with a hidden character inside.
      "f-Alef1": "\u0623رشيف قديم",
      "f-Alef2": "\u0627\u200b\u0654رشيف قديم",
      "f-Accent1": "Caf\u00e9",
      "f-Accent2": "Cafe\u2060\u0301",
      // Direction marks alone don't tell two folders apart.
      "f-Work1": "عمل",
      "f-Work2": "عمل\u200f",
      "f-Control": "سفر\u0085قديم",
      "f-Override": "\u202eسفر",
    };
    for (const [id, displayName] of Object.entries({ ...offered, ...refused }))
      state.folders.push({
        id,
        displayName,
        parentFolderId: "root",
        unreadItemCount: 0,
        isHidden: false,
      });
    await button(page, "Refresh").click();
    await expect(
      page.locator(".rail").getByText(offered["f-Arabic"]),
    ).toBeAttached();
    if (language === "Arabic") await button(page, "العربية").click();
    await button(page, text.rules).click();
    const dialog = page.getByRole("dialog", { name: text.rules, exact: true });
    const labels = {
      ...offered,
      // Its own direction marks are not shown.
      "f-Directed": held("تقرير 2", language),
      "f-Stay": `${offered["f-Stay"]} ${text.custom}`,
      "f-Lost": `${held(offered["f-Lost"], language)} ${text.custom}`,
    };
    const choices = async (label: string) => {
      // Not exact: the options are part of the label's text.
      const select = dialog.getByLabel(label);
      await expect(select).toBeVisible();
      const options = await select
        .locator("option")
        .evaluateAll((list) =>
          list.map((o) => [(o as HTMLOptionElement).value, o.textContent ?? ""]),
        );
      const shown = options.map(([, name]) =>
        name.replace(/\p{Default_Ignorable_Code_Point}/gu, "").normalize(),
      );
      expect(new Set(shown).size).toBe(shown.length);
      const byId = Object.fromEntries(options);
      expect(byId).toMatchObject(labels);
      for (const id of Object.keys(refused)) expect(byId).not.toHaveProperty(id);
      return byId;
    };
    await choices(text.runFolder);

    // What rules can't use reads as missing, never as blank or as its twin.
    const missing =
      (language === "Arabic" ? "\u2067" : "\u2066") + text.missing + "\u2069";
    const summaries = dialog.locator(".rule-summary");
    for (const i of [0, 1, 3]) {
      await expect(summaries.nth(i)).toContainText(missing);
      await expect(summaries.nth(i)).not.toContainText("رشيف");
    }
    await expect(summaries.nth(2)).toContainText(labels["f-Lost"]);
    await expect(summaries.nth(2)).not.toContainText(missing);
    await button(page, text.edit).nth(2).click();
    expect((await choices(text.moveTo))[""]).toBe(text.noMove);
    await button(page, text.cancel).click();
    await button(page, text.edit).nth(3).click();
    expect((await choices(text.moveTo))["f-Gone"]).toBe(text.missing);
    await button(page, text.cancel).click();

    await dialog.getByLabel(text.runFolder).selectOption("f-Lost");
    const on = dialog.getByRole("checkbox", { name: text.enabled, exact: true });
    for (const i of [0, 1]) {
      await button(page, text.preview).click();
      await expect(dialog.getByRole("alert")).toContainText(text.unavailable);
      expect(state.scans).toBe(0);
      await on.nth(i).click();
      await expect(on.nth(i)).not.toBeChecked();
    }
    await button(page, text.preview).click();
    await expect(dialog.locator(".rules-preview h3")).toHaveText(
      labels["f-Lost"],
    );
    await expect(dialog.locator(".rules-rows li")).toContainText(text.custom);
    const questions: string[] = [];
    const run = dialog.getByRole("button", { name: text.apply });
    page.once("dialog", (d) => {
      questions.push(d.message());
      return d.dismiss();
    });
    await run.click();
    expect(questions[0]).toContain(labels["f-Lost"]);
    expect(state.writes).toEqual([]);
    page.once("dialog", (d) => d.accept());
    await run.click();
    await expect(dialog).toContainText(text.finished);
    expect(state.writes).toEqual(['POST a {"destinationId":"f-Stay"}']);
  });

for (const [language, name, text] of [
  [
    "English",
    "Don’t\u2800move",
    {
      noMove: "Don’t move",
      missing: "(folder not found)",
      rules: "Rules",
      edit: "Edit rule",
      cancel: "Cancel",
      moveTo: "Move to",
      runFolder: "Folder to check",
      preview: "Preview",
      unavailable: "A rule uses a folder that isn’t available.",
    },
  ],
  [
    "Arabic",
    "عدم\u2800النقل",
    {
      noMove: "عدم النقل",
      missing: "(المجلد غير موجود)",
      rules: "القواعد",
      edit: "تعديل القاعدة",
      cancel: "إلغاء",
      moveTo: "نقل إلى",
      runFolder: "المجلد المراد فحصه",
      preview: "معاينة",
      unavailable: "تستخدم إحدى القواعد مجلدًا غير متاح.",
    },
  ],
] as const)
  test(`a Braille blank can't imitate the choice not to move in ${language}`, async ({
    page,
  }) => {
    const state = await mailbox(
      page,
      [mail("a")],
      [
        rule("braille", { actions: { move: "f-Braille" } }),
        rule("none", { enabled: false, actions: { read: true } }),
      ],
    );
    state.folders.push({
      id: "f-Braille",
      displayName: name,
      parentFolderId: "root",
      unreadItemCount: 0,
      isHidden: false,
    });
    await button(page, "Refresh").click();
    await expect(page.locator(".rail").getByText(name)).toBeAttached();
    if (language === "Arabic") await button(page, "العربية").click();
    await button(page, text.rules).click();
    const dialog = page.getByRole("dialog", { name: text.rules, exact: true });
    const options = async (label: string) => {
      // Not exact: the options are part of the label's text.
      const select = dialog.getByLabel(label);
      await expect(select).toBeVisible();
      return select
        .locator("option")
        .evaluateAll((list) =>
          list.map((o) => [(o as HTMLOptionElement).value, o.textContent ?? ""]),
        );
    };
    const source = Object.fromEntries(await options(text.runFolder));
    expect(source).toHaveProperty("f-Projects");
    expect(source).not.toHaveProperty("f-Braille");
    // A rule without a move can't pick it up under the no-move text.
    await button(page, text.edit).nth(1).click();
    const targets = await options(text.moveTo);
    expect(targets[0]).toEqual(["", text.noMove]);
    expect(Object.fromEntries(targets)).not.toHaveProperty("f-Braille");
    await button(page, text.cancel).click();
    // A rule that already names it shows it as missing and can't run.
    await button(page, text.edit).first().click();
    expect(Object.fromEntries(await options(text.moveTo))).toMatchObject({
      "": text.noMove,
      "f-Braille": text.missing,
    });
    await button(page, text.cancel).click();
    await expect(dialog.locator(".rule-summary").first()).toContainText(
      text.missing,
    );
    await button(page, text.preview).click();
    await expect(dialog.getByRole("alert")).toContainText(text.unavailable);
    await expect(dialog.locator(".rules-preview")).toHaveCount(0);
    expect(state.scans).toBe(0);
    expect(state.writes).toEqual([]);
  });

for (const [language, text] of [
  [
    "English",
    {
      direction: "ltr",
      isolate: "\u2066",
      turned: "f-Move",
      noMove: "Don’t move",
      rules: "Rules",
      edit: "Edit rule",
      cancel: "Cancel",
      enabled: "On",
      moveTo: "Move to",
      runFolder: "Folder to check",
      preview: "Preview",
      apply: /^Apply to/,
      changed: "Stopped because something changed in Outlook.",
    },
  ],
  [
    "Arabic",
    {
      direction: "rtl",
      isolate: "\u2067",
      turned: "f-Naql",
      noMove: "عدم النقل",
      rules: "القواعد",
      edit: "تعديل القاعدة",
      cancel: "إلغاء",
      enabled: "مفعّلة",
      moveTo: "نقل إلى",
      runFolder: "المجلد المراد فحصه",
      preview: "معاينة",
      apply: /^تطبيق على/,
      changed: "توقف التطبيق لأن شيئًا تغير في Outlook.",
    },
  ],
] as const)
  test(`folder names keep one direction everywhere in ${language}`, async ({
    page,
  }) => {
    const { direction } = text;
    // Name, then its words, numbers and brackets from left to right on each
    // page. A bracket in right-to-left text is drawn mirrored.
    const numbers = {
      "f-Split": ["1عمل2", "1 عمل 2", "2 عمل 1"],
      "f-Joined": ["12عمل", "12 عمل", "عمل 12"],
      "f-After": ["عمل12", "عمل 12", "12 عمل"],
      "f-Year1": ["2027 تقرير", "2027 تقرير", "تقرير 2027"],
      "f-Year2": ["تقرير 2027", "تقرير 2027", "2027 تقرير"],
      "f-Year3": ["2027 Work", "2027 Work", "2027 Work"],
      "f-Year4": ["Work 2027", "Work 2027", "Work 2027"],
      "f-Date1": ["2027-01-02 Work", "2027 01 02 Work", "2027 01 02 Work"],
      "f-Date2": ["Work 2027-02-01", "Work 2027 02 01", "Work 2027 02 01"],
      "f-Date3": ["يوم 2027-01-02", "يوم 2027 01 02", "2027 01 02 يوم"],
      "f-Date4": ["يوم 2027-02-01", "يوم 2027 02 01", "2027 02 01 يوم"],
      "f-Date5": ["2027-01-02 يوم", "2027 01 02 يوم", "يوم 2027 01 02"],
      "f-Indic1": ["يوم ٢٠٢٧-٠١-٠٢", "يوم ٢٠٢٧ ٠١ ٠٢", "٢٠٢٧ ٠١ ٠٢ يوم"],
      "f-Indic2": ["١عمل٢", "١ عمل ٢", "٢ عمل ١"],
      "f-Indic3": ["١٢عمل", "١٢ عمل", "عمل ١٢"],
      "f-Latin1": ["Old (Work)", "Old ( Work )", ") Work ( Old"],
      "f-Latin2": ["(Work) Old", "( Work ) Old", "Old ) Work ("],
      "f-Arabic1": ["قديم (عمل)", "قديم ( عمل )", ") عمل ( قديم"],
      "f-Arabic2": ["(عمل) قديم", "( عمل ) قديم", "قديم ) عمل ("],
      "f-Both1": ["قديم (Work)", "قديم ( Work )", ") Work ( قديم"],
      "f-Both2": ["(Work) قديم", "( Work ) قديم", "قديم ) Work ("],
      "f-Digits1": ["2027 (Work)", "2027 ( Work )", ") Work ( 2027"],
      "f-Digits2": ["(Work) 2027", "( Work ) 2027", "2027 ) Work ("],
      "f-Digits3": ["٢٠٢٧ (Work)", "٢٠٢٧ ( Work )", ") Work ( ٢٠٢٧"],
      "f-Digits4": ["(Work) ٢٠٢٧", "( Work ) ٢٠٢٧", "٢٠٢٧ ) Work ("],
      "f-Square": [
        "Old [Work] (2027)",
        "Old [ Work ] ( 2027 )",
        ") 2027 ( ] Work [ Old",
      ],
    } as const;
    const shown = (name: string) => text.isolate + name + "\u2069";
    const state = await mailbox(
      page,
      [
        mail("a", { parentFolderId: "f-Mixed1" }),
        mail("b", { parentFolderId: "f-Mixed2" }),
      ],
      [
        rule("one", { folder: "f-Mixed1", actions: { move: "f-Mixed2" } }),
        rule("two", { folder: "f-Mixed2", actions: { move: text.turned } }),
        ...Object.keys(numbers).map((folder) =>
          rule(folder, { folder, enabled: false, actions: { read: true } }),
        ),
      ],
    );
    const labels = {
      // With each in its own direction these two look the same.
      "f-Mixed1": "عمل ABC",
      "f-Mixed2": "ABC عمل",
      // Marks made these look like "Don't move" in one language or the other.
      "f-Move": "move Don’t",
      "f-Naql": "النقل عدم",
      ...Object.fromEntries(
        Object.entries(numbers).map(([id, [name]]) => [id, held(name, language)]),
      ),
    };
    const names = {
      ...labels,
      "f-Move": "\u200fmove\u200f Don’t",
      "f-Naql": "\u200eالنقل\u200e عدم",
      ...Object.fromEntries(
        Object.entries(numbers).map(([id, [name]]) => [id, name]),
      ),
    };
    for (const [id, displayName] of Object.entries(names))
      state.folders.push({
        id,
        displayName,
        parentFolderId: "root",
        unreadItemCount: 0,
        isHidden: false,
      });
    await button(page, "Refresh").click();
    await expect(
      page.locator(".rail").getByText(labels["f-Mixed1"]),
    ).toBeAttached();
    if (language === "Arabic") await button(page, "العربية").click();
    await button(page, text.rules).click();
    const dialog = page.getByRole("dialog", { name: text.rules, exact: true });
    await expect(dialog).toHaveCSS("direction", direction);

    const choices = async (label: string) => {
      const select = dialog.getByLabel(label);
      await expect(select).toHaveCSS("direction", direction);
      const options = await select.locator("option").evaluateAll((list) =>
        list.map((o) => {
          const { direction, unicodeBidi } = getComputedStyle(o);
          return {
            id: (o as HTMLOptionElement).value,
            name: o.textContent ?? "",
            direction,
            automatic: unicodeBidi === "plaintext",
          };
        }),
      );
      for (const option of options)
        expect(option).toMatchObject({ direction, automatic: false });
      const byId = Object.fromEntries(options.map((o) => [o.id, o.name]));
      expect(byId).toMatchObject(labels);
      expect(new Set(Object.values(byId)).size).toBe(options.length);
      return byId;
    };
    await choices(text.runFolder);
    await button(page, text.edit).first().click();
    expect((await choices(text.moveTo))[""]).toBe(text.noMove);
    await button(page, text.cancel).click();

    // Where the browser really puts the words, not only what the page says.
    const latinFirst = (at: number) =>
      dialog
        .locator(".rule-summary span > bdi")
        .nth(at)
        .evaluate((el) => {
          const node = el.firstChild as Text;
          const left = (word: string) => {
            const range = document.createRange();
            const start = node.data.indexOf(word);
            range.setStart(node, start);
            range.setEnd(node, start + word.length);
            return range.getBoundingClientRect().left;
          };
          return left("ABC") < left("عمل");
        });
    expect(await latinFirst(0)).toBe(direction === "rtl");
    expect(await latinFirst(1)).toBe(direction === "ltr");
    for (const at of [0, 1])
      await expect(
        dialog.locator(".rule-summary span > bdi").nth(at),
      ).toHaveAttribute("dir", direction);
    // The same for every word, number and bracket, after the first two rules.
    const drawn = await dialog
      .locator(".rule-summary span > bdi")
      .evaluateAll((list) =>
        list.slice(2).map((el) => {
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
        }),
      );
    expect(drawn).toEqual(
      Object.values(numbers).map(([, ltr, rtl]) =>
        direction === "ltr" ? ltr : rtl,
      ),
    );
    const summaries = dialog.locator(".rule-summary");
    await expect(summaries.nth(0)).toContainText(shown(labels["f-Mixed2"]));
    await expect(summaries.nth(1)).toContainText(shown(labels[text.turned]));

    await dialog.getByLabel(text.runFolder).selectOption("f-Mixed1");
    await button(page, text.preview).click();
    const heading = dialog.locator(".rules-preview h3 > bdi");
    await expect(heading).toHaveText(labels["f-Mixed1"]);
    await expect(heading).toHaveAttribute("dir", direction);
    const row = dialog.locator(".rules-rows li");
    await expect(row).toContainText(shown(labels["f-Mixed2"]));
    const run = dialog.getByRole("button", { name: text.apply });
    let question = "";
    page.once("dialog", (d) => {
      question = d.message();
      return d.dismiss();
    });
    await run.click();
    expect(question).toContain(shown(labels["f-Mixed1"]));
    expect(state.writes).toEqual([]);

    // Only the shown name loses its marks. A folder renamed to exactly what is
    // shown is no longer the one that was previewed.
    await dialog.getByLabel(text.runFolder).selectOption("f-Mixed2");
    await button(page, text.preview).click();
    await expect(row).toContainText(shown(labels[text.turned]));
    change(text.turned, { displayName: labels[text.turned] })(state);
    page.once("dialog", (d) => d.accept());
    await run.click();
    await expect(dialog).toContainText(text.changed);
    expect(state.writes).toEqual([]);
  });

for (const [language, text] of [
  [
    "English",
    {
      isolate: "\u2066",
      rules: "Rules",
      runFolder: "Folder to check",
      preview: "Preview",
      unavailable: "A rule uses a folder that isn’t available.",
      apply: /^Apply to/,
      finished: "Finished.",
    },
  ],
  [
    "Arabic",
    {
      isolate: "\u2067",
      rules: "القواعد",
      runFolder: "المجلد المراد فحصه",
      preview: "معاينة",
      unavailable: "تستخدم إحدى القواعد مجلدًا غير متاح.",
      apply: /^تطبيق على/,
      finished: "اكتمل التطبيق.",
    },
  ],
] as const)
  test(`dated folders import and run, lookalikes with numbers don't, in ${language}`, async ({
    page,
  }) => {
    const state = await mailbox(
      page,
      [mail("a", { parentFolderId: "f-Date1" })],
      [rule("twin", { folder: "f-Date1", actions: { move: "f-Twin1" } })],
    );
    const names = {
      "f-Date1": "2027-01-02 Work",
      "f-Date2": "Work 2027-02-01",
      "f-Joined": "12عمل",
      // Only a hidden mark apart.
      "f-Twin1": "1عمل2",
      "f-Twin2": "1\u200fعمل2",
    };
    for (const [id, displayName] of Object.entries(names))
      state.folders.push({
        id,
        displayName,
        parentFolderId: "root",
        unreadItemCount: 0,
        isHidden: false,
      });
    await button(page, "Refresh").click();
    await expect(
      page.locator(".rail").getByText(names["f-Date1"]),
    ).toBeAttached();
    if (language === "Arabic") await button(page, "العربية").click();
    await button(page, text.rules).click();
    const dialog = page.getByRole("dialog", { name: text.rules, exact: true });
    const source = dialog.getByLabel(text.runFolder);
    for (const [id, offered] of [
      ["f-Date1", 1],
      ["f-Date2", 1],
      ["f-Joined", 1],
      ["f-Twin1", 0],
      ["f-Twin2", 0],
    ] as const)
      await expect(source.locator(`option[value="${id}"]`)).toHaveCount(offered);

    // A rule into a lookalike stops before any message is read.
    await source.selectOption("f-Date1");
    await button(page, text.preview).click();
    await expect(dialog.getByRole("alert")).toContainText(text.unavailable);
    expect(state.scans).toBe(0);
    expect(state.writes).toEqual([]);
    const boxes = dialog.getByRole("checkbox");
    await boxes.first().click();
    await expect(boxes.first()).not.toBeChecked();

    // Another mailbox's IDs, so the names decide.
    const entry = (name: string, target: string) => ({
      name,
      folder: "old-1",
      conditions: [{ field: "subject", op: "contains", value: "invoice" }],
      actions: [{ type: "move", value: target }],
    });
    await dialog.locator('input[type="file"]').setInputFiles({
      name: "r.json",
      mimeType: "application/json",
      buffer: Buffer.from(
        JSON.stringify({
          format: "bareed-rules",
          version: 1,
          folders: {
            "old-1": { name: names["f-Date1"], role: "" },
            "old-2": { name: names["f-Date2"], role: "" },
            "old-3": { name: names["f-Twin1"], role: "" },
          },
          templates: {},
          rules: [entry("Dated", "old-2"), entry("Lookalike", "old-3")],
        }),
      ),
    });
    await expect(dialog.locator(".rules-rejected li")).toHaveText(["Lookalike"]);
    await expect(boxes).toHaveCount(2);
    await expect(boxes.nth(1)).not.toBeChecked();
    await boxes.nth(1).click();
    await expect(boxes.nth(1)).toBeChecked();

    const shown = (name: string) => text.isolate + held(name, language) + "\u2069";
    await button(page, text.preview).click();
    await expect(dialog.locator(".rules-rows li")).toContainText(
      shown(names["f-Date2"]),
    );
    const run = dialog.getByRole("button", { name: text.apply });
    let question = "";
    page.once("dialog", (d) => {
      question = d.message();
      return d.dismiss();
    });
    await run.click();
    expect(question).toContain(shown(names["f-Date1"]));
    expect(state.writes).toEqual([]);
    page.once("dialog", (d) => d.accept());
    await run.click();
    await expect(dialog).toContainText(text.finished);
    expect(state.writes).toEqual(['POST a {"destinationId":"f-Date2"}']);
  });

test("a large folder stops at 200 messages and says so", async ({ page }) => {
  const state = await mailbox(
    page,
    Array.from({ length: 230 }, (_, i) => mail("m" + i)),
    [rule("r")],
  );
  await open(page);
  await preview(page);
  await expect(panel(page)).toContainText("Checked 200 messages.");
  await expect(panel(page)).toContainText("Older messages in this folder");
  expect(state.scans).toBe(4);
  expect(state.writes).toEqual([]);
});

test("sign-out warns about rules, deletes them and unreadable rules never run", async ({
  page,
}) => {
  const state = await mailbox(page, [mail("a")], [
    rule("good"),
    rule("bad", { exceptions: [{ field: "sender", op: "regex", value: "(" }] }),
  ]);
  await open(page);
  await expect(panel(page).getByRole("alert")).toContainText("can’t be read");
  await expect(panel(page).getByRole("checkbox")).toHaveCount(0);
  await button(page, "Close").click();
  const stored = () =>
    page.evaluate((k) => sessionStorage.getItem(k) !== null, key);
  const messages: string[] = [];
  page.once("dialog", (dialog) => {
    messages.push(dialog.message());
    return dialog.dismiss();
  });
  await button(page, "Sign out").click();
  expect(await stored()).toBe(true);
  page.once("dialog", (dialog) => dialog.accept());
  await button(page, "Sign out").click();
  await expect(button(page, "Sign in with Microsoft")).toBeEnabled();
  expect(await stored()).toBe(false);
  expect(messages.join()).toContain("delete the folder rules");
  expect(state.writes).toEqual([]);
});

test("import takes whole rules only, leaves them off, and export reads back", async ({
  page,
}) => {
  const state = await mailbox(page, [mail("a")]);
  const desktop = (name: string, change: Record<string, unknown> = {}) => ({
    name,
    enabled: true,
    mode: "all",
    folder: "inbox-there",
    conditions: [{ field: "subject", op: "contains", value: "invoice" }],
    exceptions: [],
    actions: [{ type: "mark read" }, { type: "move", value: "p" }],
    stop: false,
    ...change,
  });
  const upload = (rules: unknown[], version = 1) =>
    panel(page)
      .locator('input[type="file"]')
      .setInputFiles({
        name: "rules.json",
        mimeType: "application/json",
        buffer: Buffer.from(
          JSON.stringify({
            format: "bareed-rules",
            version,
            folders: {
              "inbox-there": { name: "Posteingang", role: "inbox" },
              p: { name: "Projects", role: "" },
              trash: { name: "Deleted Items", role: "trash" },
              crowd: { name: "Crowd", role: "" },
            },
            templates: {},
            rules,
          }),
        ),
      });
  await open(page);
  await upload([desktop("Newer")], 2);
  await expect(panel(page).getByRole("alert")).toContainText("isn’t a Bareed");
  await upload([
    desktop("Good"),
    desktop("Regex exception", {
      exceptions: [{ field: "subject", op: "regex", value: "a|b" }],
    }),
    desktop("Any folder", { folder: "" }),
    desktop("Deletes", { actions: [{ type: "move", value: "trash" }] }),
    desktop("Forwards", {
      actions: [{ type: "mark read" }, { type: "forward", value: "x@y.test" }],
    }),
    desktop("Future", { unknown: true }),
    desktop("Crowd", {
      actions: Array.from({ length: 500 }, () => ({
        type: "move",
        value: "crowd",
      })),
    }),
    desktop("Long label", {
      conditions: [{ field: "sender", op: "domain", value: label64 }],
    }),
    desktop("Dots", {
      exceptions: [
        { field: "sender", op: "equals", value: "bill..smith@kite.test" },
      ],
    }),
  ]);
  await expect(panel(page)).toContainText("Imported 1 rules.");
  await expect(panel(page).locator(".rules-rejected li")).toHaveText([
    "Regex exception",
    "Any folder",
    "Deletes",
    "Forwards",
    "Future",
    "Crowd",
    "Long label",
    "Dots",
  ]);
  // A rule that can't be used never makes Bareed look its folders up.
  expect(state.folderReads).not.toContain("crowd");
  expect(state.folderReads).toContain("p");
  await expect(panel(page).getByRole("checkbox")).not.toBeChecked();
  const saving = page.waitForEvent("download");
  await button(page, "Export").click();
  const file = JSON.parse(await readFile(await (await saving).path(), "utf8"));
  expect(file).toEqual({
    format: "bareed-rules",
    version: 1,
    folders: {
      "f-inbox": { name: "inbox", role: "inbox" },
      "f-Projects": { name: "Projects", role: "" },
    },
    templates: {},
    rules: [
      desktop("Good", {
        enabled: false,
        folder: "f-inbox",
        actions: [{ type: "mark read" }, { type: "move", value: "f-Projects" }],
      }),
    ],
  });
  expect(state.writes).toEqual([]);
});

for (const status of [400, 404])
  test(`an opaque ID answered with ${status} still falls back to its role`, async ({
    page,
  }) => {
    const state = await mailbox(page, [mail("a")]);
    state.special.AQMkADold = status;
    await open(page);
    await panel(page)
      .locator('input[type="file"]')
      .setInputFiles(imapFile("AQMkADold", { name: "Inbox", role: "inbox" }));
    await expect(panel(page)).toContainText("Imported 2 rules.");
    await expect(panel(page).locator(".rules-rejected")).toHaveCount(0);
    expect(state.folderReads).toContain("AQMkADold");
    expect(state.writes).toEqual([]);
  });

test("folder rules, automatic Inbox rules and Cc/Bcc never share permissions", async ({
  page,
}) => {
  const state = await mailbox(page, [mail("a")], [rule("r")]);
  const { prompts } = state.provider;
  const inboxRules = "/mailFolders/inbox/messageRules";
  // An automatic rule in Outlook, with its own in-memory copy.
  const automatic: Record<string, unknown> = {
    id: "auto",
    sequence: 1,
    displayName: "Receipts",
    isEnabled: true,
    isReadOnly: false,
    hasError: false,
    conditions: { subjectContains: ["Receipt"] },
    actions: { markAsRead: true },
  };
  const automaticCalls: string[] = [];
  await page.context().route(
    (url) => url.pathname.includes(inboxRules),
    async (route) => {
      const request = route.request();
      const write = request.method() !== "GET";
      automaticCalls.push(request.method());
      expect(request.headers().authorization).toBe(
        `Bearer MailboxSettings.${write ? "ReadWrite" : "Read"}-alex`,
      );
      if (write) Object.assign(automatic, request.postDataJSON());
      return route.fulfill({
        json: request.url().endsWith("/auto")
          ? automatic
          : { value: [automatic] },
        headers: { "access-control-allow-origin": "*" },
      });
    },
  );
  // Everything else, folder rules and sending included, uses the mail token.
  const mailTokens = new Set<string | undefined>();
  page.on("request", (request) => {
    const url = new URL(request.url());
    if (
      url.origin === "https://graph.microsoft.com" &&
      request.method() !== "OPTIONS" &&
      !url.pathname.includes(inboxRules)
    )
      mailTokens.add(request.headers().authorization);
  });
  const stored = () => page.evaluate((k) => sessionStorage.getItem(k), key);
  const before = await stored();
  const runFolderRules = async (id: string) => {
    await open(page);
    await preview(page);
    await apply(page, 1);
    await expect(panel(page)).toContainText("Finished.");
    expect(state.writes.splice(0)).toEqual([
      `PATCH ${id} {"isRead":true}`,
      `POST ${id} {"destinationId":"f-Projects"}`,
    ]);
    await button(page, "Close").click();
  };

  // Signing in and running folder rules asks for mail access only.
  await runFolderRules("a");
  expect(prompts).toHaveLength(1);
  expect(prompts[0].get("scope")?.split(" ")).toEqual(
    expect.arrayContaining(["Mail.ReadWrite", "Mail.Send"]),
  );
  expect(prompts[0].get("scope")).not.toContain("MailboxSettings");

  // Automatic rules ask on their own, one step at a time.
  await button(page, "Outlook Inbox rules").click();
  const server = page.getByRole("dialog", { name: "Outlook Inbox rules" });
  await expect(button(page, "Allow reading rules")).toBeEnabled();
  expect(prompts).toHaveLength(1);
  expect(automaticCalls).toEqual([]);
  await button(page, "Allow reading rules").click();
  await expect(server.getByRole("listitem")).toContainText("Receipts");
  await expect(button(page, "Disable")).toHaveCount(0);
  await button(page, "Allow managing rules").click();
  await button(page, "Disable").click();
  await button(page, "Confirm in Outlook").click();
  await expect(server.getByRole("status")).toContainText(
    "Change verified in Outlook.",
  );
  expect(automatic.isEnabled).toBe(false);
  expect(prompts).toHaveLength(3);
  for (const [i, scope] of [
    [1, "MailboxSettings.Read"],
    [2, "MailboxSettings.ReadWrite"],
  ] as const) {
    const asked = prompts[i].get("scope")!.split(" ");
    expect(asked).toContain(scope);
    expect(asked.filter((s) => s.startsWith("Mail."))).toEqual([]);
  }
  // Managing them touched neither the folder rules nor any message.
  expect(await stored()).toBe(before);
  expect(state.writes).toEqual([]);
  await button(page, "Close rules").click();

  // Folder rules still run with the mail token and leave the others alone.
  const calls = automaticCalls.length;
  state.mails.push(mail("b"));
  await runFolderRules("b");

  await button(page, "New message").click();
  for (const [label, name] of [
    ["To", "friend"],
    ["Cc", "copy"],
    ["Bcc", "hidden"],
  ])
    await page
      .getByLabel(label, { exact: true })
      .fill(name + "@example.test");
  await page.getByLabel("Message body").fill("Travel details");
  await button(page, "Send").click();
  await expect(page.getByText("Confirmed in Sent")).toBeVisible();
  expect(state.provider.draft).toMatchObject({
    toRecipients: [person("friend@example.test")],
    ccRecipients: [person("copy@example.test")],
    bccRecipients: [person("hidden@example.test")],
  });

  expect(automaticCalls).toHaveLength(calls);
  expect(prompts).toHaveLength(3);
  expect([...mailTokens]).toEqual(["Bearer synthetic-alex"]);
  expect(state.provider.unexpected).toEqual([]);
});

test("Arabic rules fit a phone from the editor to the result", async ({
  page,
}, info) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const state = await mailbox(page, [mail("a")], [rule("r")]);
  await button(page, "العربية").click();
  await button(page, "القائمة").click();
  await button(page, "القواعد").click();
  const rules = page.getByRole("dialog", { name: "القواعد" });
  const fits = () =>
    rules
      .locator(".rules-content")
      .evaluate((el) => el.scrollWidth <= el.clientWidth);
  await expect(rules).toHaveCSS("direction", "rtl");
  // Latin text starts at the right edge, like the Arabic around it.
  const startsRight = (selector: string) =>
    rules.locator(selector).evaluate((el) => {
      const edge = el.parentElement!.getBoundingClientRect().right;
      return Math.abs(edge - el.getBoundingClientRect().right) < 1;
    });
  expect(await startsRight(".rule-summary > bdi")).toBe(true);
  for (const menu of await rules.getByRole("combobox").all())
    await expect(menu).toHaveCSS("appearance", "none");
  await button(page, "تعديل القاعدة").click();
  await button(page, "إضافة استثناء").click();
  expect(await fits()).toBe(true);
  await page.screenshot({ path: info.outputPath("arabic-rule-editor.png") });
  // An incomplete exception can't be saved.
  await button(page, "حفظ القاعدة").click();
  await expect(rules.getByRole("alert")).toBeVisible();
  await button(page, "إلغاء").click();
  await button(page, "معاينة").click();
  await expect(rules.locator(".rules-rows li")).toHaveCount(1);
  expect(await startsRight(".rules-rows li > bdi")).toBe(true);
  expect(await fits()).toBe(true);
  page.once("dialog", (dialog) => dialog.accept());
  await rules.getByRole("button", { name: /^تطبيق على/ }).click();
  await expect(rules).toContainText("اكتمل التطبيق.");
  await page.screenshot({ path: info.outputPath("arabic-rule-result.png") });
  expect(state.writes).toHaveLength(2);
});

// Nested folders.
const sub = (
  id: string,
  parent: string,
  displayName: string,
  change: Record<string, unknown> = {},
) => ({
  id,
  displayName,
  parentFolderId: parent,
  unreadItemCount: 0,
  isHidden: false,
  ...change,
});
// As a path is shown: each sign held between marks of the page's direction.
const path = (language: "English" | "Arabic", ...names: string[]) => {
  const mark = language === "Arabic" ? "\u200f" : "\u200e";
  return names.map((n) => held(n, language)).join(`${mark} \u203a ${mark}`);
};
const optionsOf = (page: Page, label: string) =>
  page
    .getByRole("dialog")
    .getByLabel(label)
    .locator("option")
    .evaluateAll((list) =>
      Object.fromEntries(
        list.map((o) => [(o as HTMLOptionElement).value, o.textContent ?? ""]),
      ),
    );
async function nestedMailbox(
  page: Page,
  folders: ReturnType<typeof sub>[],
  mails: Mail[],
  rules?: unknown,
) {
  const state = await mailbox(page, mails, rules);
  // One refresh, after every change. Once this folder shows, the counts are in
  // the sidebar's list and no other answer is on its way to replace it.
  state.folders.push(...folders, sub("f-Ready", "root", "Ready"));
  await button(page, "Refresh").click();
  await expect(page.locator(".rail").getByText("Ready")).toBeAttached();
  return state;
}
const years = () => [
  sub("f-P27", "f-Projects", "2027"),
  sub("f-C27", "f-Clients", "2027"),
  sub("f-Old", "f-C27", "Old"),
];

for (const [language, text] of [
  [
    "English",
    {
      rules: "Rules",
      runFolder: "Folder to check",
      preview: "Preview",
      apply: /^Apply to/,
      finished: "Finished.",
      archive: "Archive",
    },
  ],
  [
    "Arabic",
    {
      rules: "القواعد",
      runFolder: "المجلد المراد فحصه",
      preview: "معاينة",
      apply: /^تطبيق على/,
      finished: "اكتمل التطبيق.",
      archive: "الأرشيف",
    },
  ],
] as const)
  test(`nested folders with one name show their paths and move by ID in ${language}`, async ({
    page,
  }, info) => {
    const state = await nestedMailbox(
      page,
      [...years(), sub("f-A27", "f-archive", "2027")],
      [mail("a", { parentFolderId: "f-P27" })],
      [rule("r", { folder: "f-P27", actions: { move: "f-Old" } })],
    );
    if (language === "Arabic") await button(page, "العربية").click();
    await button(page, text.rules).click();
    const dialog = page.getByRole("dialog", { name: text.rules, exact: true });
    const source = path(language, "Projects", "2027");
    const target = path(language, "Clients", "2027", "Old");
    await expect(dialog.locator(".rule-summary")).toContainText(source);
    await expect(dialog.locator(".rule-summary")).toContainText(target);
    const options = await optionsOf(page, text.runFolder);
    expect(options).toMatchObject({
      "f-Projects": "Projects",
      "f-P27": source,
      "f-C27": path(language, "Clients", "2027"),
      "f-Old": target,
      "f-A27": path(language, text.archive, "2027"),
    });
    expect(new Set(Object.values(options)).size).toBe(
      Object.keys(options).length,
    );
    // Only folders that hold others are opened.
    expect([...new Set(state.opened)].sort()).toEqual([
      "f-C27",
      "f-Clients",
      "f-Projects",
      "f-archive",
    ]);
    // The sidebar stays top-level.
    await expect(
      page.locator(".folder-list").getByText("2027"),
    ).toHaveCount(0);

    await dialog.getByLabel(text.runFolder).selectOption("f-P27");
    await button(page, text.preview).click();
    await expect(dialog.locator(".rules-preview h3")).toHaveText(source);
    await expect(dialog.locator(".rules-rows li")).toContainText(target);
    await page.screenshot({
      path: info.outputPath(`nested-${language}.png`),
    });
    const run = dialog.getByRole("button", { name: text.apply });
    let question = "";
    page.once("dialog", (d) => {
      question = d.message();
      return d.dismiss();
    });
    await run.click();
    expect(question).toContain(source);
    expect(state.writes).toEqual([]);
    state.opened = [];
    state.folderReads = [];
    page.once("dialog", (d) => d.accept());
    await run.click();
    await expect(dialog).toContainText(text.finished);
    expect(state.writes).toEqual(['POST a {"destinationId":"f-Old"}']);
    // The check before the run opens only the folders on the two paths.
    expect(state.opened.slice(0, 3).sort()).toEqual([
      "f-C27",
      "f-Clients",
      "f-Projects",
    ]);
    // Each folder above was read again before the move.
    for (const id of ["f-Projects", "f-Clients", "f-C27", "f-P27", "f-Old"])
      expect(state.folderReads).toContain(id);
    expect(state.provider.unexpected).toEqual([]);
  });

test("a message in a nested folder starts a rule for that folder", async ({
  page,
}) => {
  const state = await nestedMailbox(page, years(), []);
  await page
    .context()
    .route(/\/messages\/msg(?:\+|%2B)1(?:=|%3D)\?/, (route) =>
      route.fulfill({
        json: {
          id: "msg+1=",
          parentFolderId: "f-P27",
          subject: "Trip plans",
          from: person("maya@example.test"),
          toRecipients: [],
          isRead: true,
          isDraft: false,
          hasAttachments: false,
          body: { contentType: "text", content: "Travel notes" },
        },
        headers: { "access-control-allow-origin": "*" },
      }),
    );
  await page.getByText("Trip plans").first().click();
  await button(page, "Create rule").click();
  await expect(panel(page).getByLabel("In folder")).toHaveValue("f-P27");
  expect(state.writes).toEqual([]);
});

for (const [name, act] of [
  ["renamed", change("f-C27", { displayName: "2026" })],
  ["moved", change("f-C27", { parentFolderId: "f-archive" })],
  ["deleted", change("f-C27", { parentFolderId: "f-deleteditems" })],
  ["inside a deleted folder", change("f-Clients", { parentFolderId: "f-deleteditems" })],
] as const)
  for (const when of ["before the run", "during the run"] as const)
    test(`a destination whose parent is ${name} ${when} gets no more mail`, async ({
      page,
    }) => {
      const state = await nestedMailbox(
        page,
        years(),
        [mail("a"), mail("b")],
        [rule("r", { actions: { read: true, move: "f-Old" } })],
      );
      await open(page);
      await preview(page);
      await expect(rows(page)).toHaveCount(2);
      if (when === "before the run") act(state);
      else state.written = () => act(state);
      await apply(page, 2);
      await expect(panel(page)).toContainText("something changed in Outlook");
      await expect(panel(page).locator(".rules-result li")).toHaveText(
        when === "before the run"
          ? ["Not attempted: 2"]
          : ["Partly applied, not moved: 1", "Not attempted: 1"],
      );
      expect(state.writes).toEqual(
        when === "before the run" ? [] : ['PATCH a {"isRead":true}'],
      );
      expect(state.mails.map((m) => m.parentFolderId)).toEqual([
        "f-inbox",
        "f-inbox",
      ]);
    });

test("excluded, hidden, search and lookalike nested folders are never offered", async ({
  page,
}) => {
  const state = await nestedMailbox(
    page,
    [
      ...years(),
      sub("f-Trash1", "f-deleteditems", "Trashed"),
      sub("f-Junk1", "f-junkemail", "Junked"),
      sub("f-Sent1", "f-sentitems", "Posted"),
      sub("f-Hide", "f-Projects", "Hidden", { isHidden: true }),
      sub("f-Hide1", "f-Hide", "Below hidden"),
      // Without an answer about visibility, or with a search behind it.
      sub("f-Vague", "f-Projects", "Vague", { isHidden: undefined }),
      sub("f-Search", "f-Projects", "Search", {
        "@odata.type": "#microsoft.graph.mailSearchFolder",
      }),
      // Two names that look the same, and what one of them holds.
      sub("f-Twin1", "f-Projects", "Twin"),
      sub("f-Twin2", "f-Projects", "\uff34win\u200b"),
      sub("f-Below", "f-Twin1", "Below"),
      // A top-level name that reads like a path, and one that only might.
      sub("f-Fake", "root", "Projects \u203a 2027"),
      sub("f-Slash", "root", "Clients/2027"),
      sub("f-Free", "root", "Plans \u203a 2027"),
    ],
    [mail("a")],
    [rule("r", { actions: { move: "f-Below" } })],
  );
  await open(page);
  await expect(button(page, "Preview")).toBeEnabled();
  const options = await optionsOf(page, "Folder to check");
  expect(Object.keys(options).sort()).toEqual(
    [
      "f-Clients",
      "f-Free",
      "f-Projects",
      "f-Ready",
      "f-archive",
      "f-inbox",
    ].sort(),
  );
  // A sign inside a name is doubled, so it never reads as a path.
  expect(options["f-Free"]).toBe(held("Plans \u203a\u203a 2027", "English"));
  for (const id of ["f-deleteditems", "f-junkemail", "f-sentitems", "f-Hide"])
    expect(state.opened).not.toContain(id);
  await expect(panel(page).locator(".rule-summary")).toContainText(
    "(folder not found)",
  );
  await preview(page);
  await expect(panel(page).getByRole("alert")).toContainText("isn’t available");
  expect(state.scans).toBe(0);
  expect(state.writes).toEqual([]);
});

test("nested folders on later pages are found and a short list is left out", async ({
  page,
}) => {
  const state = await nestedMailbox(
    page,
    Array.from({ length: 5 }, (_, i) =>
      sub("f-Sub" + i, "f-Projects", "Team " + "ABCDE"[i]),
    ),
    [mail("a")],
    [rule("r", { actions: { move: "f-Sub4" } })],
  );
  state.childPageSize = 2;
  await open(page);
  const target = path("English", "Projects", "Team E");
  await expect(panel(page).locator(".rule-summary")).toContainText(target);
  expect(state.opened).toEqual(["f-Projects", "f-Projects", "f-Projects"]);
  await preview(page);
  await expect(rows(page)).toContainText(target);

  // Outlook counts five but lists four.
  state.inside["f-Projects"] = {
    value: state.folders
      .filter((f) => f.parentFolderId === "f-Projects")
      .slice(0, 4),
  };
  await apply(page, 1);
  await expect(panel(page)).toContainText("something changed in Outlook");
  await preview(page);
  await expect(panel(page).getByRole("alert")).toContainText("isn’t available");
  await expect(panel(page)).toContainText("Some nested folders couldn’t be");
  expect(Object.keys(await optionsOf(page, "Folder to check"))).toContain(
    "f-Projects",
  );
  expect(await optionsOf(page, "Folder to check")).not.toHaveProperty("f-Sub0");
  expect(state.writes).toEqual([]);
});

const childUrl =
  "https://graph.microsoft.com/v1.0/me/mailFolders/f-Projects/childFolders";
for (const [name, answer] of [
  ["a server error", 500],
  ["a missing parent", 404],
  ["a listing that isn't one", { value: null }],
  ["a folder without an ID", { value: [{ displayName: "2027" }] }],
  [
    "a well-known name as an ID",
    { value: [sub("drafts", "f-Projects", "2027")] },
  ],
  [
    "a folder that belongs elsewhere",
    { value: [sub("f-P27", "f-Clients", "2027")] },
  ],
  ["a cycle", { value: [sub("f-Projects", "f-Projects", "Projects")] }],
  [
    "a folder listed twice",
    {
      value: [
        sub("f-P27", "f-Projects", "2027"),
        sub("f-P27", "f-Projects", "2027"),
      ],
    },
  ],
  [
    "a page that repeats",
    {
      value: [sub("f-P27", "f-Projects", "2027")],
      "@odata.nextLink":
        childUrl + "?includeHiddenFolders=true&$skiptoken=again",
    },
  ],
  [
    "a next page outside Outlook",
    {
      value: [sub("f-P27", "f-Projects", "2027")],
      "@odata.nextLink": "https://example.test/v1.0/me/mailFolders/x",
    },
  ],
] as const)
  test(`${name} inside a folder keeps rules off until a retry`, async ({
    page,
  }) => {
    const state = await nestedMailbox(
      page,
      years(),
      [mail("a")],
      [rule("r", { actions: { move: "f-P27" } })],
    );
    const alert = panel(page).getByRole("alert");
    state.inside["f-Projects"] = answer;
    await open(page);
    await expect(alert).toContainText("nested Outlook folders");
    await expect(button(page, "Preview")).toHaveCount(0);
    // The repeated page is asked for once and never followed again.
    expect(state.opened.filter((id) => id === "f-Projects")).toHaveLength(
      name === "a page that repeats" ? 2 : 1,
    );
    delete state.inside["f-Projects"];
    await button(page, "Retry").click();
    await preview(page);
    await expect(rows(page)).toHaveCount(1);

    // The same answer after the preview stops the run before it starts.
    state.inside["f-Projects"] = answer;
    await apply(page, 1);
    await expect(panel(page)).toContainText("Not attempted: 1");
    expect(state.mails).toEqual([mail("a")]);
    expect(state.writes).toEqual([]);
    expect(state.provider.unexpected).toEqual([]);
  });

test("a mailbox with too many folders keeps its top level and says so", async ({
  page,
}) => {
  const state = await nestedMailbox(
    page,
    Array.from({ length: 1001 }, (_, i) =>
      sub("f-Many" + i, "f-Clients", "Client " + i),
    ),
    [mail("a")],
    [rule("r")],
  );
  await open(page);
  await expect(panel(page)).toContainText("Some nested folders couldn’t be");
  expect(Object.keys(await optionsOf(page, "Folder to check")).sort()).toEqual(
    ["f-Clients", "f-Projects", "f-Ready", "f-archive", "f-inbox"].sort(),
  );
  expect(state.opened.length).toBeLessThanOrEqual(11);
  await preview(page);
  await apply(page, 1);
  await expect(panel(page)).toContainText("Finished.");
  expect(state.writes).toHaveLength(2);
});

test("exports name nested folders by path, and import never swaps them", async ({
  page,
}) => {
  const rules = [rule("r", { folder: "f-P27", actions: { move: "f-C27" } })];
  const state = await nestedMailbox(page, years(), [], rules);
  const stored = () => page.evaluate((k) => sessionStorage.getItem(k), key);
  await open(page);
  const buffer = await readFile(await download(page));
  // The desktop joins an Outlook folder's path the same way.
  expect(JSON.parse(buffer.toString("utf8")).folders).toEqual({
    "f-P27": {
      name: "Projects / 2027",
      role: "",
      path: ["Projects", "2027"],
      topRole: "",
    },
    "f-C27": {
      name: "Clients / 2027",
      role: "",
      path: ["Clients", "2027"],
      topRole: "",
    },
  });
  const bring = async () => {
    await button(page, "Close").click();
    await page.evaluate((k) => sessionStorage.removeItem(k), key);
    await open(page);
    await panel(page)
      .locator('input[type="file"]')
      .setInputFiles({ name: "r.json", mimeType: "application/json", buffer });
  };
  await bring();
  await expect(panel(page)).toContainText("Imported 1 rules.");
  expect(await stored()).toContain('"move":"f-C27"');

  // The same ID under another parent isn't the exported folder any more, even
  // while a new folder has its old path.
  change("f-C27", { parentFolderId: "f-archive" })(state);
  state.folders.push(sub("f-New", "f-Clients", "2027"));
  await bring();
  await expect(panel(page).locator(".rules-rejected li")).toHaveText(["Rule r"]);
  expect(await stored()).toBeNull();

  // Another mailbox: the whole path decides, never the last name alone.
  state.folders = state.folders.filter(
    (f) => !["f-P27", "f-C27", "f-Old", "f-New"].includes(f.id),
  );
  state.folders.push(
    sub("f-Top", "root", "2027"),
    sub("f-NewP", "f-Projects", "2027"),
  );
  await bring();
  await expect(panel(page).locator(".rules-rejected li")).toHaveText(["Rule r"]);
  state.folders.push(sub("f-NewC", "f-Clients", "2027"));
  await bring();
  await expect(panel(page)).toContainText("Imported 1 rules.");
  const [saved] = JSON.parse((await stored())!);
  expect([saved.folder, saved.actions.move, saved.enabled]).toEqual([
    "f-NewP",
    "f-NewC",
    false,
  ]);
  expect(state.writes).toEqual([]);
});

const searchType = { "@odata.type": "#microsoft.graph.mailSearchFolder" };
for (const [what, id, parent, name] of [
  ["a folder above the destination", "f-C27", "f-Clients", "2027"],
  ["a top-level destination", "f-Projects", "root", "Projects"],
] as const)
  for (const [state, changes] of [
    ["hidden", { isHidden: true }],
    ["of unknown visibility", { isHidden: undefined }],
    ["a search folder", searchType],
  ] as const)
    for (const when of ["before", "after"] as const)
      test(`${what} found to be ${state} ${when} the mark stops the move`, async ({
        page,
      }) => {
        const box = await nestedMailbox(
          page,
          years(),
          [mail("a"), mail("b")],
          [
            rule("r", {
              actions: {
                read: true,
                move: id === "f-C27" ? "f-Old" : id,
              },
            }),
          ],
        );
        await open(page);
        await preview(page);
        await expect(rows(page)).toHaveCount(2);
        // Only the direct answer changes. ID, name, place and listing don't.
        const act = () => {
          box.special[id] = sub(id, parent, name, changes);
        };
        if (when === "before") act();
        else box.written = act;
        await apply(page, 2);
        await expect(panel(page)).toContainText("something changed in Outlook");
        await expect(panel(page).locator(".rules-result li")).toHaveText(
          when === "before"
            ? ["Not attempted: 2"]
            : ["Partly applied, not moved: 1", "Not attempted: 1"],
        );
        expect(box.writes).toEqual(
          when === "before" ? [] : ['PATCH a {"isRead":true}'],
        );
      });

test("top-level folders that are hidden or of unknown visibility aren't offered", async ({
  page,
}) => {
  await nestedMailbox(
    page,
    [
      sub("f-Hide", "root", "Hidden", { isHidden: true }),
      sub("f-Vague", "root", "Vague", { isHidden: undefined }),
    ],
    [],
  );
  await open(page);
  await expect(button(page, "Preview")).toBeEnabled();
  const options = await optionsOf(page, "Folder to check");
  expect(options).toHaveProperty("f-Ready");
  expect(options).not.toHaveProperty("f-Hide");
  expect(options).not.toHaveProperty("f-Vague");
});

test("a search folder can't borrow an ordinary folder's ID", async ({ page }) => {
  const state = await nestedMailbox(
    page,
    [...years(), sub("f-Weekly", "root", "Weekly", searchType)],
    [mail("a")],
    [rule("r", { actions: { move: "f-C27" } })],
  );
  const real = sub("f-C27", "f-Clients", "2027");
  const weekly = sub("f-Weekly", "root", "Weekly", searchType);
  const fake = sub("f-Projects", "f-Clients", "Projects", searchType);
  const alert = panel(page).getByRole("alert");
  for (const bad of [
    fake,
    { ...fake, parentFolderId: "root" },
    // A real search folder described two ways.
    { ...weekly, displayName: "Daily" },
    { ...weekly, isHidden: true },
  ]) {
    state.inside["f-Clients"] = { value: [real, bad] };
    await open(page);
    await expect(alert).toContainText("nested Outlook folders");
    await button(page, "Close").click();
  }
  // The same search folder, listed in both places, is no contradiction.
  state.inside["f-Clients"] = { value: [real, weekly] };
  await open(page);
  await preview(page);
  await expect(rows(page)).toHaveCount(1);
  state.inside["f-Clients"] = { value: [real, fake] };
  await apply(page, 1);
  await expect(panel(page)).toContainText("Not attempted: 1");
  expect(state.writes).toEqual([]);
});

test("a run never opens the folders it reads from or moves to", async ({
  page,
}) => {
  const state = await nestedMailbox(
    page,
    [...years(), sub("f-In", "f-inbox", "Family")],
    [mail("a")],
    [rule("r", { actions: { move: "f-Projects" } })],
  );
  await open(page);
  await preview(page);
  await expect(rows(page)).toHaveCount(1);
  state.inside["f-Projects"] = 500;
  state.inside["f-inbox"] = 500;
  await apply(page, 1);
  await expect(panel(page)).toContainText("Finished.");
  expect(state.writes).toEqual(['POST a {"destinationId":"f-Projects"}']);
});

const many = (count: number, make: (i: number) => ReturnType<typeof sub>[]) =>
  Array.from({ length: count }, (_, i) => make(i)).flat();
for (const [name, folders, pageSize, requests, last] of [
  [
    "1,000 nested folders in 100 requests",
    () => many(1000, (i) => [sub("f-Many" + i, "f-Clients", "Client " + i)]),
    10,
    100,
    "f-Many999",
  ],
  [
    "a 101st page",
    () => many(909, (i) => [sub("f-Many" + i, "f-Clients", "Client " + i)]),
    9,
    100,
    undefined,
  ],
  [
    "100 folders that hold others",
    () =>
      many(100, (i) => [
        sub("f-Top" + i, "root", "Top " + i),
        sub("f-Many" + i, "f-Top" + i, "Inside"),
      ]),
    100,
    100,
    "f-Many99",
  ],
  [
    "101 folders that hold others",
    () =>
      many(101, (i) => [
        sub("f-Top" + i, "root", "Top " + i),
        sub("f-Many" + i, "f-Top" + i, "Inside"),
      ]),
    100,
    0,
    undefined,
  ],
] as const)
  test(`the traversal limit at ${name}`, async ({ page }) => {
    const state = await nestedMailbox(page, folders(), []);
    state.childPageSize = pageSize;
    await open(page);
    await expect(button(page, "Preview")).toBeEnabled({ timeout: 20000 });
    expect(state.opened).toHaveLength(requests);
    const options = await optionsOf(page, "Folder to check");
    const nested = Object.keys(options).filter((id) => id.startsWith("f-Many"));
    const note = panel(page).getByText("Some nested folders couldn’t be");
    if (last) {
      expect(options).toHaveProperty(last);
      await expect(note).toHaveCount(0);
    } else {
      expect(nested).toEqual([]);
      expect(options).toHaveProperty("f-Clients");
      await expect(note).toBeVisible();
    }
  });

const pages = (count: number) =>
  many(count * 10, (i) => [sub("f-Many" + i, "f-Clients", "Client " + i)]);
for (const [count, at] of [
  // A retry makes 100 requests of 99 pages, the last one allowed among them.
  [99, 1],
  [99, 50],
  [99, 99],
  // And 101 of 100 pages, which is one too many.
  [100, 1],
  [100, 50],
  [100, 100],
] as const)
  test(`a retry of page ${at} of ${count} counts towards the 100 requests`, async ({
    page,
  }) => {
    const state = await nestedMailbox(page, pages(count), []);
    state.childPageSize = 10;
    state.throttled = { [at]: "0" };
    await open(page);
    await expect(button(page, "Preview")).toBeEnabled({ timeout: 20000 });
    expect(state.opened).toHaveLength(100);
    const options = await optionsOf(page, "Folder to check");
    const nested = Object.keys(options).filter((id) => id.startsWith("f-Many"));
    expect(nested).toHaveLength(count === 99 ? 990 : 0);
    expect(options).toHaveProperty("f-Clients");
    await expect(
      panel(page).getByText("Some nested folders couldn’t be"),
    ).toHaveCount(count === 99 ? 0 : 1);
    await expect(panel(page).getByRole("alert")).toHaveCount(0);
  });

test("a run stops unwritten when a retry takes its check past 100 requests", async ({
  page,
}) => {
  const state = await nestedMailbox(
    page,
    [...pages(100).slice(1), sub("f-Target", "f-Clients", "Target")],
    [mail("a")],
    [rule("r", { actions: { read: true, move: "f-Target" } })],
  );
  state.childPageSize = 10;
  await open(page);
  await expect(button(page, "Preview")).toBeEnabled({ timeout: 20000 });
  await preview(page);
  await expect(rows(page)).toHaveCount(1, { timeout: 20000 });
  state.opened = [];
  state.throttled = { 100: "0" };
  // Hold the refresh that follows, to count only what the check reads.
  const [list, releaseList] = pause();
  const lists = state.lists;
  await apply(page, 1);
  await expect.poll(() => state.lists).toBe(lists + 1);
  state.holdList = list;
  await expect(panel(page)).toContainText("something changed in Outlook", {
    timeout: 20000,
  });
  expect(state.opened).toHaveLength(100);
  await expect(panel(page)).toContainText("Not attempted: 1");
  expect(state.writes).toEqual([]);
  expect(state.mails).toEqual([mail("a")]);
  // The places are free again for that refresh.
  state.throttled = {};
  state.holdList = undefined;
  releaseList();
  await expect(button(page, "Preview")).toBeEnabled({ timeout: 20000 });
  expect(state.opened).toHaveLength(200);
  expect(state.insideWaiting).toBe(0);
});

const pause = () => {
  let release = (_answer?: unknown) => {};
  const wait = new Promise<unknown>((resolve) => {
    release = resolve;
  });
  return [wait, (answer?: unknown) => release(answer)] as const;
};
for (const listing of ["the same", "another"] as const)
  test(`a mailbox refresh that ends with ${listing} list while rules read folders`, async ({
    page,
  }) => {
    const state = await nestedMailbox(
      page,
      [
        sub("f-P27", "f-Projects", "2027"),
        ...many(30, (i) => [sub("f-Many" + i, "f-Clients", "Client " + i)]),
      ],
      [],
    );
    state.childPageSize = 10;
    const [list, releaseList] = pause();
    const [inside, releaseInside] = pause();
    state.holdList = list;
    state.holdInside = { "f-Projects": inside, "f-Clients": inside };
    // New mail alone changes nothing for rules.
    state.folders.find((f) => f.id === "f-inbox")!.unreadItemCount = 7;
    await button(page, "Refresh").click();
    await open(page);
    await expect.poll(() => state.opened.length).toBe(2);
    if (listing === "another")
      change("f-Projects", { displayName: "Plans" })(state);
    releaseList();
    await expect(page.locator(".rail .folder-count")).toHaveText("7");
    state.holdInside = {};
    releaseInside();

    await expect(button(page, "Preview")).toBeEnabled();
    const options = await optionsOf(page, "Folder to check");
    expect(options).toHaveProperty("f-Many29");
    expect(options["f-Projects"]).toBe(
      listing === "another" ? "Plans" : "Projects",
    );
    // A replaced walk ends with the two requests it had sent. The new one
    // starts after them, so together they stay within the limit.
    const whole = ["f-Clients", "f-Clients", "f-Clients", "f-Projects"];
    expect([...state.opened].sort()).toEqual(
      (listing === "another"
        ? ["f-Clients", "f-Projects", ...whole]
        : whole
      ).sort(),
    );
    expect(state.insidePeak).toBe(2);
    expect(state.insideWaiting).toBe(0);
  });

for (const ending of ["ends", "fails"] as const)
  test(`rules unlock once after a run, when its mailbox refresh ${ending}`, async ({
    page,
  }) => {
    const state = await nestedMailbox(
      page,
      years(),
      [mail("a")],
      [rule("r", { actions: { move: "f-C27" } })],
    );
    await open(page);
    await preview(page);
    await expect(rows(page)).toHaveCount(1);
    const [list, releaseList] = pause();
    // The run has read its folders by now. Only the refresh is left to wait.
    state.written = () => {
      state.holdList = list;
    };
    await apply(page, 1);
    await expect(panel(page)).toContainText("Finished.");
    await expect(button(page, "Preview")).toBeDisabled();
    await expect(button(page, "New rule")).toBeDisabled();
    if (ending === "fails") state.failList = true;
    state.holdList = undefined;
    releaseList();
    await preview(page);
    // That one click was enough. The moved message is gone from the preview.
    await expect(panel(page)).toContainText("Checked 0 messages.");
    expect(state.writes).toEqual(['POST a {"destinationId":"f-C27"}']);
  });

const late = async (page: Page, act: () => void, ...parents: string[]) => {
  const answers = parents.map((id) =>
    page.waitForResponse((r) => r.url().includes(id)),
  );
  act();
  for (const answer of answers) await (await answer).finished();
  // Time for the page to act on them, if it still would.
  await page.evaluate(() => new Promise((done) => setTimeout(done, 100)));
};
// One refresh of the mailbox starts before the rules window opens and is held.
async function heldRefresh(page: Page) {
  const state = await nestedMailbox(
    page,
    years(),
    [mail("a")],
    [rule("r", { actions: { move: "f-C27" } })],
  );
  const [list, releaseList] = pause();
  state.holdList = list;
  const before = state.lists;
  await button(page, "Refresh").click();
  await expect.poll(() => state.lists).toBe(before + 1);
  state.holdList = undefined;
  await open(page);
  await expect(button(page, "Preview")).toBeEnabled();
  state.opened = [];
  return { state, releaseList };
}
const bringOne = (page: Page) =>
  panel(page)
    .locator('input[type="file"]')
    .setInputFiles({
      name: "r.json",
      mimeType: "application/json",
      buffer: Buffer.from(
        JSON.stringify({
          format: "bareed-rules",
          version: 1,
          folders: { "f-inbox": { name: "inbox", role: "inbox" } },
          templates: {},
          rules: [
            {
              name: "Brought",
              folder: "f-inbox",
              conditions: [
                { field: "subject", op: "contains", value: "invoice" },
              ],
              actions: [{ type: "mark read" }],
            },
          ],
        }),
      ),
    });
for (const act of ["preview", "import"] as const)
  for (const outcome of ["success", "failure"] as const) {
    const finished = (page: Page) =>
      act === "preview"
        ? expect(rows(page)).toHaveCount(1)
        : expect(panel(page)).toContainText("Imported 1 rules.");
    // The window is as the newer reading left it, and can read again.
    const intact = async (page: Page) => {
      await expect(panel(page).getByRole("alert")).toHaveCount(0);
      await expect(panel(page).locator(".rule-summary").first()).toContainText(
        path("English", "Clients", "2027"),
      );
      await finished(page);
      await preview(page);
      await expect(rows(page)).toHaveCount(1);
    };

    test(`a walk overtaken by ${act === "preview" ? "a preview" : "an import"} can't undo it with a late ${outcome}`, async ({
      page,
    }) => {
      const { state, releaseList } = await heldRefresh(page);
      const both = (wait: Promise<unknown>) => ({
        "f-Projects": wait,
        "f-Clients": wait,
      });
      const [newer, releaseNewer] = pause();
      state.holdInside = both(newer);
      if (act === "preview") await preview(page);
      else await bringOne(page);
      await expect.poll(() => state.opened.length).toBe(2);
      // The refresh ends now, and its list starts a walk of its own. Only one
      // of its two requests finds a place. The other waits in line.
      const [older, releaseOlder] = pause();
      state.holdInside = both(older);
      releaseList();
      await expect.poll(() => state.opened.length).toBe(3);
      expect(state.insideWaiting).toBe(3);
      // Two places come free: one for that request, one to finish the newer.
      releaseNewer();
      await finished(page);
      // Nothing waits for the walk that was overtaken, with both still out.
      await expect(button(page, "Preview")).toBeEnabled();
      expect([...state.opened].sort()).toEqual([
        "f-C27",
        "f-Clients",
        "f-Clients",
        "f-Projects",
        "f-Projects",
      ]);
      expect(state.insideWaiting).toBe(2);
      state.holdInside = {};
      const calls = state.opened.length;
      state.inside["f-Clients"] =
        outcome === "failure"
          ? 500
          : { value: [sub("f-C27", "f-Clients", "Older")] };
      await late(
        page,
        releaseOlder,
        "f-Clients/childFolders",
        "f-Projects/childFolders",
      );
      // It stopped there, and never opened what Clients holds.
      expect(state.opened).toHaveLength(calls);
      state.inside = {};
      // Every place is free again.
      await intact(page);
      expect(state.insidePeak).toBe(3);
      expect(state.insideWaiting).toBe(0);
      expect(state.writes).toEqual([]);
    });

    test(`a mailbox refresh overtaken by ${act === "preview" ? "a preview" : "an import"} can't undo it with a late ${outcome}`, async ({
      page,
    }) => {
      const { state, releaseList } = await heldRefresh(page);
      if (act === "preview") await preview(page);
      else await bringOne(page);
      await finished(page);
      await expect(button(page, "Preview")).toBeEnabled();
      const calls = state.opened.length;
      if (outcome === "failure") state.failList = true;
      else state.listed["f-Clients"] = { displayName: "Older" };
      await late(page, releaseList, "/mailFolders?");
      state.listed = {};
      expect(state.opened).toHaveLength(calls);
      const rail = page.locator(".rail");
      await expect(rail.getByText("Clients")).toBeAttached();
      await expect(rail.getByText("Older")).toHaveCount(0);
      await expect(rail.locator('[role="alert"]')).toHaveCount(0);
      await intact(page);
      expect(state.writes).toEqual([]);
    });
  }

for (const outcome of ["success", "failure"] as const)
  test(`closed rules windows leave the line, and their late ${outcome} lets the next one read`, async ({
    page,
  }) => {
    const state = await nestedMailbox(
      page,
      years(),
      [mail("a")],
      [rule("r", { actions: { move: "f-C27" } })],
    );
    const [inside, release] = pause();
    state.holdInside = { "f-Projects": inside, "f-Clients": inside };
    await open(page);
    await expect.poll(() => state.opened.length).toBe(2);
    await button(page, "Close").click();
    // The second window gets the last place. Its other request never leaves.
    await open(page);
    await expect.poll(() => state.opened.length).toBe(3);
    await button(page, "Close").click();
    await open(page);
    await expect(panel(page)).toContainText("Checking nested folders");
    expect(state.opened).toHaveLength(3);

    state.holdInside = {};
    release(outcome === "failure" ? 500 : undefined);
    await preview(page);
    await expect(rows(page)).toHaveCount(1);
    await expect(panel(page).getByRole("alert")).toHaveCount(0);
    // Two closed windows, then the third and its preview, each in full.
    const whole = ["f-C27", "f-Clients", "f-Projects"];
    expect([...state.opened].sort()).toEqual(
      ["f-Clients", "f-Projects", "f-Projects", ...whole, ...whole].sort(),
    );
    expect(state.insidePeak).toBe(3);
    expect(state.insideWaiting).toBe(0);
    expect(state.writes).toEqual([]);
  });

// Follows the page's own timers, as Bareed drops the body of a 429 and its
// response may never count as finished. Nothing else in Bareed waits 4 seconds.
// Needs the clock installed before the page loads.
const retryAfter = "4";
async function retryDelays(page: Page) {
  await page.evaluate((length) => {
    const seen = { started: 0, cancelled: 0 };
    const waiting = new Set<unknown>();
    const start = window.setTimeout as (...args: unknown[]) => number;
    const cancel = window.clearTimeout;
    Object.assign(window, {
      retryDelays: seen,
      setTimeout: (run: () => void, ms?: number, ...args: unknown[]) => {
        if (ms !== length) return start(run, ms, ...args);
        const timer: number = start(() => {
          waiting.delete(timer);
          run();
        }, ms);
        waiting.add(timer);
        seen.started++;
        return timer;
      },
      clearTimeout: (timer?: number) => {
        if (waiting.delete(timer)) seen.cancelled++;
        cancel(timer);
      },
    });
  }, Number(retryAfter) * 1000);
  return (started: number, cancelled: number) =>
    expect
      .poll(() => page.evaluate(() => Reflect.get(window, "retryDelays")))
      .toEqual({ started, cancelled });
}
// Runs every timer that is left from a retry delay.
const outlastRetry = (page: Page) =>
  page.clock.fastForward(Number(retryAfter) * 1000 + 500);

test("rules windows closed during a retry delay never send the retry", async ({
  page,
}) => {
  await page.clock.install();
  const state = await nestedMailbox(
    page,
    years(),
    [mail("a")],
    [rule("r", { actions: { move: "f-C27" } })],
  );
  const delays = await retryDelays(page);
  // One request of each window. Together they would hold all three places.
  state.throttled = { 1: retryAfter, 3: retryAfter, 5: retryAfter };
  for (const window of [1, 2, 3]) {
    await open(page);
    await delays(window, window - 1);
    await expect.poll(() => state.opened.length).toBe(window * 2);
    await button(page, "Close").click();
    await delays(window, window);
  }
  await open(page);
  await preview(page);
  await expect(rows(page)).toHaveCount(1);
  // The fourth window and its preview, each in full, and no retry.
  expect(state.opened).toHaveLength(12);
  await outlastRetry(page);
  // A retry would be counted before this preview's three.
  await preview(page);
  await expect(rows(page)).toHaveCount(1);
  expect(state.opened).toHaveLength(15);
  await delays(3, 3);
  await expect(panel(page).getByRole("alert")).toHaveCount(0);
  expect(state.insidePeak).toBeLessThanOrEqual(3);
  expect(state.insideWaiting).toBe(0);
});

test("a walk replaced by a preview during a retry delay never sends the retry", async ({
  page,
}) => {
  await page.clock.install();
  const { state, releaseList } = await heldRefresh(page);
  const delays = await retryDelays(page);
  const [newer, releaseNewer] = pause();
  state.holdInside = { "f-Projects": newer, "f-Clients": newer };
  await preview(page);
  await expect.poll(() => state.opened.length).toBe(2);
  state.holdInside = {};
  state.throttled = { 3: retryAfter };
  // The refresh starts a walk whose first request is told to wait.
  releaseList();
  await delays(1, 0);
  releaseNewer();
  await expect(rows(page)).toHaveCount(1);
  await expect(button(page, "Preview")).toBeEnabled();
  await delays(1, 1);
  // Its other request had its turn, as had the rest of the preview.
  await expect.poll(() => state.opened.length).toBe(5);
  await outlastRetry(page);
  await expect(panel(page).getByRole("alert")).toHaveCount(0);
  // A retry would be counted before this preview's three.
  await preview(page);
  await expect(rows(page)).toHaveCount(1);
  expect(state.opened).toHaveLength(8);
  await delays(1, 1);
  expect(state.insidePeak).toBe(3);
  expect(state.writes).toEqual([]);
});

for (const [use, change, name] of [
  ["reads from", { folder: "f-X" }, "Reports"],
  ["moves to", { actions: { move: "f-X" } }, "Reports"],
  ["moves below", { actions: { move: "f-Y" } }, "Reports / 2027"],
] as const)
  for (const order of ["first", "last"] as const)
    test(`no export when a rule ${use} one of two folders with one ID, the real one ${order}`, async ({
      page,
    }) => {
      const real = sub("f-X", "root", "Reports");
      const other = sub("f-X", "root", "Plans", { childFolderCount: 0 });
      const rules = [
        rule("plain"),
        rule("r", change),
        rule("off", { ...change, enabled: false }),
      ];
      const state = await nestedMailbox(
        page,
        [
          ...(order === "first" ? [real, other] : [other, real]),
          ...(use === "moves below" ? [sub("f-Y", "f-X", "2027")] : []),
        ],
        [],
        rules,
      );
      const files: string[] = [];
      page.on("download", (file) => files.push(file.suggestedFilename()));
      const stored = () =>
        page.evaluate((k) => sessionStorage.getItem(k), key);
      const before = await stored();
      await open(page);
      await button(page, "Export").click();
      await expect(panel(page).getByRole("alert")).toContainText(
        "Outlook lists two folders with the same ID",
      );
      await button(page, "Close").click();
      await button(page, "العربية").click();
      await button(page, "القواعد").click();
      const arabic = page.getByRole("dialog", { name: "القواعد", exact: true });
      await arabic.getByRole("button", { name: "تصدير", exact: true }).click();
      await expect(arabic.getByRole("alert")).toContainText(
        "يعرض Outlook مجلدين بالمعرّف نفسه",
      );
      await arabic.getByRole("button", { name: "إغلاق", exact: true }).click();
      await button(page, "English").click();
      expect(files).toEqual([]);
      expect(await stored()).toBe(before);

      // Once only one folder has the ID, the whole list is exported.
      state.folders = state.folders.filter((f) => f !== other);
      await button(page, "Refresh").click();
      await expect(page.locator(".rail").getByText("Plans")).toHaveCount(0);
      await open(page);
      const file = JSON.parse(await readFile(await download(page), "utf8"));
      const id = use === "moves below" ? "f-Y" : "f-X";
      expect(file.folders[id].name).toBe(name);
      expect(file.rules).toHaveLength(3);
      await expect(panel(page).getByRole("alert")).toHaveCount(0);
      expect(state.writes).toEqual([]);
    });

test("a failed list ends the walk beside it", async ({ page }) => {
  const state = await nestedMailbox(
    page,
    [
      sub("f-P27", "f-Projects", "2027"),
      ...many(30, (i) => [sub("f-Many" + i, "f-Clients", "Client " + i)]),
    ],
    [],
  );
  state.childPageSize = 10;
  // One folder fails while the other, with two more pages, is on its way.
  const [inside, release] = pause();
  state.holdInside["f-Clients"] = inside;
  state.inside["f-Projects"] = { value: null };
  const failed = page.waitForResponse((r) =>
    r.url().includes("f-Projects/childFolders"),
  );
  await open(page);
  await (await failed).finished();
  release();
  await expect(panel(page).getByRole("alert")).toContainText(
    "nested Outlook folders",
  );
  expect([...state.opened].sort()).toEqual(["f-Clients", "f-Projects"]);
});

for (const levels of [10, 11])
  test(`a folder tree ${levels} levels deep`, async ({ page }) => {
    const state = await nestedMailbox(
      page,
      many(levels, (i) => [
        sub(
          "f-Level" + (i + 1),
          i ? "f-Level" + i : "root",
          "Level " + "ABCDEFGHIJK"[i],
        ),
      ]),
      [],
    );
    await open(page);
    await expect(button(page, "Preview")).toBeEnabled();
    const options = await optionsOf(page, "Folder to check");
    expect(options).toHaveProperty("f-Level10");
    expect(options).not.toHaveProperty("f-Level11");
    await expect(
      panel(page).getByText("Some nested folders couldn’t be"),
    ).toHaveCount(levels - 10);
    expect(state.opened).toHaveLength(9);
  });

// One text, three folders: a top-level name, and a path from Clients or Inbox.
const lookalikes = {
  top: [sub("f-X", "root", "Clients / 2027")],
  nested: [sub("f-X", "f-Clients", "2027")],
};
for (const [from, to] of [
  ["top", "nested"],
  ["nested", "top"],
  ["top", "top"],
  ["nested", "nested"],
] as const)
  for (const parts of [true, false])
    test(`a ${from} folder exported ${parts ? "with" : "without"} its parts meets a ${to} one`, async ({
      page,
    }) => {
      const state = await nestedMailbox(
        page,
        [...lookalikes[from]],
        [],
        [rule("r", { actions: { move: "f-X" } })],
      );
      await open(page);
      const file = JSON.parse(await readFile(await download(page), "utf8"));
      expect(file.folders["f-X"]).toEqual({
        name: "Clients / 2027",
        role: "",
        path: from === "top" ? ["Clients / 2027"] : ["Clients", "2027"],
        topRole: "",
      });
      if (!parts) {
        delete file.folders["f-X"].path;
        delete file.folders["f-X"].topRole;
      }
      const bring = async () => {
        await button(page, "Close").click();
        await page.evaluate((k) => sessionStorage.removeItem(k), key);
        await open(page);
        await panel(page)
          .locator('input[type="file"]')
          .setInputFiles({
            name: "r.json",
            mimeType: "application/json",
            buffer: Buffer.from(JSON.stringify(file)),
          });
      };
      const stored = () =>
        page.evaluate((k) => sessionStorage.getItem(k), key);
      // The mailbox that has the ID always knows its folder.
      await bring();
      await expect(panel(page)).toContainText("Imported 1 rules.");
      expect(await stored()).toContain('"move":"f-X"');

      state.folders = state.folders
        .filter((f) => f.id !== "f-X")
        .concat(lookalikes[to].map((f) => ({ ...f, id: "f-Y" })));
      await bring();
      if (parts && from === to) {
        await expect(panel(page)).toContainText("Imported 1 rules.");
        expect(await stored()).toContain('"move":"f-Y"');
      } else {
        await expect(panel(page).locator(".rules-rejected li")).toHaveText([
          "Rule r",
        ]);
        expect(await stored()).toBeNull();
      }
      expect(state.writes).toEqual([]);
    });

test("damaged parts and another kind of top folder are refused", async ({
  page,
}) => {
  // Here Inbox has another name, and an ordinary folder is called "Inbox".
  const state = await nestedMailbox(
    page,
    [
      sub("f-Plain", "root", "Inbox"),
      sub("f-Travel", "f-Plain", "Travel"),
      sub("f-C27", "f-Clients", "2027"),
    ],
    [],
  );
  const record = (change: object) => ({
    name: "Inbox / Travel",
    role: "",
    path: ["Inbox", "Travel"],
    topRole: "",
    ...change,
  });
  const records = {
    Ordinary: record({}),
    Standard: record({ topRole: "inbox" }),
    Swapped: record({ path: ["Clients", "2027"] }),
    Split: record({ path: ["Inbox / Travel"] }),
    Text: record({ path: "Inbox / Travel" }),
    Number: record({ path: [1] }),
    "No parts": record({ path: undefined }),
    "No top": record({ topRole: undefined }),
    "Odd top": record({ topRole: "drafts" }),
    "Two roles": record({ role: "inbox" }),
    "IMAP path": { name: "Clients/2027", role: "" },
    "IMAP dots": { name: "INBOX.Travel", role: "" },
  };
  change("f-inbox", { displayName: "Posteingang" })(state);
  await open(page);
  await panel(page)
    .locator('input[type="file"]')
    .setInputFiles({
      name: "r.json",
      mimeType: "application/json",
      buffer: Buffer.from(
        JSON.stringify({
          format: "bareed-rules",
          version: 1,
          folders: {
            "old-in": { name: "Inbox", role: "inbox" },
            ...Object.fromEntries(
              Object.entries(records).map(([name, r]) => ["old-" + name, r]),
            ),
          },
          templates: {},
          rules: Object.keys(records).map((name) => ({
            name,
            folder: "old-in",
            conditions: [{ field: "subject", op: "contains", value: "invoice" }],
            actions: [{ type: "move", value: "old-" + name }],
          })),
        }),
      ),
    });
  await expect(panel(page).locator(".rules-rejected li")).toHaveText(
    Object.keys(records).slice(1),
  );
  const saved = JSON.parse(
    (await page.evaluate((k) => sessionStorage.getItem(k), key))!,
  );
  expect(saved.map((r: Rule) => [r.name, r.enabled, r.actions])).toEqual([
    ["Ordinary", false, { move: "f-Travel" }],
  ]);
  expect(state.writes).toEqual([]);
});

test("mounted desktop shared-mailbox folder refs never retarget personal folders", async ({
  page,
}) => {
  const state = await nestedMailbox(
    page,
    [
      sub("f-SalesProj", "root", "Sales / Projects"),
      sub("f-Team", "root", "Team"),
      sub("f-Team27", "f-Team", "2027"),
    ],
    [],
  );
  await open(page);
  await panel(page)
    .locator('input[type="file"]')
    .setInputFiles({
      name: "shared.json",
      mimeType: "application/json",
      buffer: Buffer.from(
        JSON.stringify({
          format: "bareed-rules",
          version: 1,
          folders: {
            "old-in": { name: "Inbox", role: "inbox" },
            "v1:shared:m1:inbox": { name: "Sales / Inbox", role: "inbox" },
            "v1:shared:m1:proj": {
              name: "Sales / Projects",
              role: "",
              path: ["Sales / Projects"],
              topRole: "",
            },
            "v1:shared:m1:nested": {
              name: "Team / 2027",
              role: "",
              path: ["Team", "2027"],
              topRole: "",
            },
            "old-team": { name: "Team", role: "" },
          },
          templates: {},
          rules: [
            {
              name: "Mounted scope",
              folder: "v1:shared:m1:inbox",
              conditions: [{ field: "subject", op: "contains", value: "a" }],
              actions: [{ type: "mark read" }],
            },
            {
              name: "Mounted move literal",
              folder: "old-in",
              conditions: [{ field: "subject", op: "contains", value: "b" }],
              actions: [{ type: "move", value: "v1:shared:m1:proj" }],
            },
            {
              name: "Mounted move nested",
              folder: "old-in",
              conditions: [{ field: "subject", op: "contains", value: "c" }],
              actions: [{ type: "move", value: "v1:shared:m1:nested" }],
            },
            {
              name: "Mounted omitted metadata",
              folder: "v1:shared:m1:omitted",
              conditions: [{ field: "subject", op: "contains", value: "d" }],
              actions: [{ type: "mark read" }],
            },
            {
              name: "Personal rule",
              folder: "old-in",
              conditions: [{ field: "subject", op: "contains", value: "e" }],
              actions: [{ type: "move", value: "old-team" }],
            },
          ],
        }),
      ),
    });
  await expect(panel(page).locator(".rules-rejected li")).toHaveText([
    "Mounted scope",
    "Mounted move literal",
    "Mounted move nested",
    "Mounted omitted metadata",
  ]);
  const saved = JSON.parse(
    (await page.evaluate((k) => sessionStorage.getItem(k), key))!,
  );
  expect(
    saved.map((r: Rule) => [r.name, r.enabled, r.folder, r.actions]),
  ).toEqual([["Personal rule", false, "f-inbox", { move: "f-Team" }]]);
  expect(state.writes).toEqual([]);
});

const ordinaryType = { "@odata.type": "#microsoft.graph.mailFolder" };
const archiveNow = (change: object = {}) => ({
  ...sub("f-archive", "root", "archive"),
  childFolderCount: 1,
  ...change,
});
for (const [name, lookup, listing] of [
  ["a search folder only in the list", {}, searchType],
  ["a search folder only by its name", searchType, {}],
  ["an unknown type in the list", ordinaryType, { "@odata.type": "#other" }],
  ["hidden only in the list", {}, { isHidden: true }],
  ["named differently in the list", {}, { displayName: "Old" }],
] as const)
  test(`Archive that is ${name} stops a move into it or below it`, async ({
    page,
  }) => {
    const state = await nestedMailbox(
      page,
      [sub("f-A27", "f-archive", "2027")],
      [mail("a")],
      [rule("r", { actions: { read: true, move: "f-A27" } })],
    );
    const contradict = () => {
      state.special.archive = archiveNow(lookup);
      state.listed["f-archive"] = listing;
    };
    const noFolders = panel(page).getByText("Rules need your Outlook folders");
    await open(page);
    await preview(page);
    await expect(rows(page)).toHaveCount(1);
    // Right before the run.
    contradict();
    await apply(page, 1);
    await expect(panel(page)).toContainText("something changed in Outlook");
    await expect(panel(page)).toContainText("Not attempted: 1");
    await expect(noFolders).toBeVisible();

    // Before a preview, in a window that opened while all was well.
    delete state.special.archive;
    state.listed = {};
    await button(page, "Close").click();
    await button(page, "Refresh").click();
    await open(page);
    await expect(button(page, "Preview")).toBeEnabled();
    contradict();
    await preview(page);
    await expect(noFolders).toBeVisible();
    await expect(rows(page)).toHaveCount(0);
    expect(state.scans).toBe(1);
    expect(state.writes).toEqual([]);
    // The sidebar still shows the mailbox.
    await expect(
      page.locator(".rail").getByText("Archive", { exact: true }),
    ).toBeAttached();
  });

for (const [name, lookup, listing] of [
  ["by its name", ordinaryType, {}],
  ["in the list", {}, ordinaryType],
] as const)
  test(`an ordinary type given only ${name} is no contradiction`, async ({
    page,
  }) => {
    const state = await nestedMailbox(
      page,
      [sub("f-A27", "f-archive", "2027")],
      [mail("a")],
      [rule("r", { actions: { move: "f-A27" } })],
    );
    state.special.archive = archiveNow(lookup);
    state.listed["f-archive"] = listing;
    await open(page);
    await preview(page);
    await apply(page, 1);
    await expect(panel(page)).toContainText("Finished.");
    expect(state.writes).toEqual(['POST a {"destinationId":"f-A27"}']);
  });
