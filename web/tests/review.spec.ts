import { expect, test, type Page } from "@playwright/test";
import { login, outlook } from "./outlook";

const button = (page: Page, name: string) =>
  page.getByRole("button", { name, exact: true });
const body = (page: Page) => page.getByLabel("Message body");
const to = (page: Page) => page.getByLabel("To", { exact: true });
const send = (page: Page) => button(page, "Send").click();
const sends = (provider: Awaited<ReturnType<typeof outlook>>) =>
  provider.calls.filter((request) => request.url().endsWith("/send"));

async function compose(page: Page) {
  await button(page, "New message").click();
  await to(page).fill("friend@example.test");
  await body(page).fill("Travel details");
  await page.locator('input[type="file"]').setInputFiles({
    name: "map.txt",
    mimeType: "text/plain",
    buffer: Buffer.from("map"),
  });
  await expect(page.getByText("map.txt")).toBeVisible();
}

test("cyclic continuations stop in folders, attachments and the message list", async ({
  page,
}) => {
  const provider = await outlook(page);
  provider.cycle = true;
  await login(page);
  await expect(page.locator(".rail").getByRole("alert")).toBeVisible();
  await button(page, "Load more").click();
  await expect(page.locator(".list-pane").getByRole("alert")).toBeVisible();
  await expect(button(page, "Load more")).toHaveCount(0);
  await page.getByText("Trip plans").first().click();
  await expect(page.locator(".reading-pane").getByRole("alert")).toBeVisible();
  expect(provider.calls.filter((r) => r.url().includes("$skip="))).toHaveLength(
    3,
  );
});

test("unsafe continuations fail before a request is dispatched", async ({
  page,
}) => {
  const provider = await outlook(page);
  for (const link of [
    "https://graph.microsoft.com.evil.invalid/v1.0/me/messages",
    "http://graph.microsoft.com/v1.0/me/messages",
    "https://graph.microsoft.com/v1.0/groups/a/messages",
    "https://graph.microsoft.com:444/v1.0/me/messages",
  ]) {
    provider.next = link;
    if (!provider.calls.length) await login(page);
    else {
      await page.reload();
      await expect(page.getByText("Trip plans")).toBeVisible();
    }
    await button(page, "Load more").click();
    await expect(page.locator(".list-pane").getByRole("alert")).toBeVisible();
  }
  expect(provider.unexpected).toEqual([]);
});

test("a search from Sent normalizes first and shows the sender of incoming mail", async ({
  page,
}) => {
  const provider = await outlook(page);
  await login(page);
  await button(page, "Sent").click();
  const search = page.getByRole("searchbox");
  await search.fill('  "\\  ');
  await search.press("Enter");
  await expect(search).toHaveValue("");
  await expect(page.getByRole("heading", { name: "Sent" })).toBeVisible();
  await search.fill('  "summer" \\ plans  ');
  await search.press("Enter");
  await expect(page.getByText("Maya Green")).toBeVisible();
  expect(
    provider.calls
      .map((r) => new URL(r.url()).searchParams.get("$search"))
      .filter(Boolean),
  ).toEqual(['"summer plans"']);
  await button(page, "Clear search").click();
  await expect(page.getByRole("heading", { name: "Sent" })).toBeVisible();
});

test("a 202 polls only Sent through delayed visibility, with a finite limit", async ({
  page,
}) => {
  const provider = await outlook(page);
  provider.missingSent = 2;
  await login(page);
  await compose(page);
  await send(page);
  await expect(page.getByText("Confirmed in Sent")).toBeVisible();
  expect(sends(provider)).toHaveLength(1);
  provider.confirmed = false;
  await compose(page);
  await send(page);
  await expect(button(page, "Check Sent")).toBeEnabled({ timeout: 8000 });
  expect(sends(provider)).toHaveLength(2);
  expect(
    provider.calls.filter((r) => r.url().includes("/sentitems/messages/")),
  ).toHaveLength(7);
});

for (const status of [400, 401]) {
  test(
    "a rejected " +
      status +
      " unlocks text and files and safely retries the same draft",
    async ({ page }) => {
      const provider = await outlook(page);
      provider.sendStatus = status;
      await login(page);
      await compose(page);
      await send(page);
      await expect(body(page)).toBeEditable();
      await expect(body(page)).toHaveValue("Travel details");
      await expect(page.getByText("map.txt")).toBeVisible();
      expect(sends(provider)).toHaveLength(1);
      provider.sendStatus = 202;
      if (status === 401) {
        await button(page, "Sign in with Microsoft").click();
        await button(page, "Recover draft").click();
      } else {
        await page.reload();
        await button(page, "Recover draft").click();
      }
      await send(page);
      await expect(page.getByText("Confirmed in Sent")).toBeVisible();
      expect(sends(provider)).toHaveLength(2);
      expect(
        provider.calls.filter(
          (r) => r.method() === "POST" && !r.url().endsWith("/send"),
        ),
      ).toHaveLength(2);
    },
  );
}

test("a rejected draft changed in Outlook is never submitted blindly", async ({
  page,
}) => {
  const provider = await outlook(page);
  provider.sendStatus = 400;
  await login(page);
  await compose(page);
  await send(page);
  await expect(body(page)).toBeEditable();
  provider.draftRevision = "revision2";
  await send(page);
  await expect(page.getByText(/Couldn’t prepare mail/)).toBeVisible();
  expect(sends(provider)).toHaveLength(1);
});

test("an ambiguous failure stays locked after reload and Check Sent never posts", async ({
  page,
}) => {
  const provider = await outlook(page);
  provider.sendStatus = 503;
  await login(page);
  await compose(page);
  await send(page);
  await expect(button(page, "Check Sent")).toBeEnabled();
  // Folder discovery can finish between pointer down and up on Recover draft.
  // The incoming list must not move the button out from under the pointer.
  let finishFolders!: () => void;
  const held = new Promise<void>((resolve) => {
    finishFolders = resolve;
  });
  await page.route(
    (url) => url.pathname === "/v1.0/me/mailFolders",
    async (route) => {
      await held;
      await route.fallback();
    },
  );
  await page.reload();
  await button(page, "Recover draft").hover();
  await page.mouse.down();
  finishFolders();
  await expect(button(page, "Projects")).toBeVisible();
  await page.mouse.up();
  await expect(body(page)).toHaveValue("Travel details");
  await expect(button(page, "Send")).toHaveCount(0);
  await button(page, "Check Sent").click();
  await expect(page.getByText("Confirmed in Sent")).toBeVisible();
  expect(sends(provider)).toHaveLength(1);
});

test("reply falls back to From, avoids repeated prefixes and validates each address", async ({
  page,
}) => {
  const provider = await outlook(page);
  provider.subject = "rE: Re: Trip plans";
  provider.replyTo = [];
  await login(page);
  await page.getByText("Trip plans").click();
  await button(page, "Reply").click();
  await expect(to(page)).toHaveValue("maya@example.test");
  await expect(page.getByLabel("Subject")).toHaveValue("Re: Trip plans");
  await body(page).fill("Thanks");
  for (const invalid of ["", "a@b.test,,c@d.test", "bad", "a@b.test,"]) {
    await to(page).fill(invalid);
    await send(page);
    await expect(page.getByText(/valid recipients/)).toBeVisible();
  }
  expect(provider.calls.some((r) => r.method() === "POST")).toBe(false);
  await to(page).fill("one@example.test, two@example.test");
  await send(page);
  await expect(page.getByText("Confirmed in Sent")).toBeVisible();
  expect(
    provider.calls.find((r) => r.url().endsWith("/createReply"))?.postDataJSON()
      .message,
  ).toMatchObject({
    subject: "Re: Trip plans",
    toRecipients: ["one", "two"].map((name) => ({
      emailAddress: { address: name + "@example.test" },
    })),
  });
});

test("an unexpected recipient on the Outlook reply blocks submission", async ({
  page,
}) => {
  const provider = await outlook(page);
  provider.extraRecipient = true;
  await login(page);
  await page.getByText("Trip plans").click();
  await button(page, "Reply").click();
  await body(page).fill("Private reply");
  await send(page);
  await expect(page.getByText(/check Outlook Drafts/i)).toBeVisible();
  expect(sends(provider)).toHaveLength(0);
});

test("editing a rejected copy prepares new content and keeps the earlier Outlook draft", async ({
  page,
}) => {
  const provider = await outlook(page);
  provider.sendStatus = 400;
  await login(page);
  await compose(page);
  await send(page);
  await expect(page.getByText(/Message not sent/i)).toBeVisible();
  await body(page).fill("Updated plans");
  await expect(page.getByText(/earlier copy/i)).toBeVisible();
  provider.sendStatus = 202;
  await send(page);
  await expect(page.getByText("Confirmed in Sent")).toBeVisible();
  expect(provider.draft.body).toMatchObject({ content: "Updated plans" });
  expect(provider.calls.some((r) => r.method() === "DELETE")).toBe(false);
  expect(sends(provider)).toHaveLength(2);
});

test("an upload without an attachment ID cannot lead to submission", async ({
  page,
}) => {
  const provider = await outlook(page);
  provider.uploadWithoutId = true;
  await login(page);
  await compose(page);
  await send(page);
  await expect(page.getByText(/check Outlook Drafts/i)).toBeVisible();
  expect(sends(provider)).toHaveLength(0);
});

test("GET throttling honors short waits and refuses unbounded delays", async ({
  page,
}) => {
  const provider = await outlook(page);
  provider.throttle = 1;
  await login(page);
  const lists = () =>
    provider.calls.filter((r) => r.url().includes("inbox/messages"));
  expect(lists()).toHaveLength(2);
  provider.throttle = 100;
  provider.retryAfter = "86400";
  await button(page, "Refresh").click();
  await expect(page.locator(".list-pane").getByRole("alert")).toBeVisible();
  expect(lists()).toHaveLength(3);
});

test("a download error can be retried and session expiry offers login", async ({
  page,
}) => {
  const provider = await outlook(page);
  await login(page);
  await page.getByText("Trip plans").click();
  provider.downloadStatus = 504;
  await page.getByRole("button", { name: /plan.txt/ }).click();
  await expect(page.getByRole("alert")).toContainText("Download failed");
  provider.downloadStatus = 401;
  await page.getByRole("button", { name: /plan.txt/ }).click();
  await expect(page.getByRole("alert")).toContainText("Session expired");
  await expect(button(page, "Sign in with Microsoft")).toBeEnabled();
});

test("account B cannot recover A's draft and signing out B retains A's cache and draft", async ({
  page,
}) => {
  const provider = await outlook(page);
  await login(page);
  await compose(page);
  await button(page, "Close").click();
  await expect(button(page, "Projects")).toBeVisible();
  provider.listStatus = 401;
  await button(page, "Refresh").click();
  await expect(page.getByRole("alert")).toContainText("Session expired");
  provider.account = "bea";
  provider.listStatus = 200;
  await button(page, "Sign in with Microsoft").click();
  await expect(page.getByText("bea@example.test")).toBeVisible();
  await expect(button(page, "Recover draft")).toHaveCount(0);
  await button(page, "New message").click();
  await body(page).fill("Bea only");
  await button(page, "Close").click();
  page.once("dialog", (dialog) => dialog.accept());
  await button(page, "Sign out").click();
  await expect(button(page, "Sign in with Microsoft")).toBeEnabled();
  const keys = await page.evaluate(() => Object.keys(sessionStorage));
  expect(
    keys.some((key) => key.startsWith("bareed.draft.v1.alex.")),
  ).toBeTruthy();
  expect(
    keys.some((key) => key.includes("alex.") && key.includes("accesstoken")),
  ).toBeTruthy();
  expect(keys.some((key) => key.includes("bea."))).toBeFalsy();
  provider.account = "alex";
  await login(page);
  await button(page, "Recover draft").click();
  await expect(body(page)).toHaveValue("Travel details");
  await expect(page.getByText("map.txt")).toBeVisible();
});

test("malformed local drafts cannot crash the mailbox or enable a stale send", async ({
  page,
}) => {
  const provider = await outlook(page);
  await login(page);
  await compose(page);
  for (const data of [
    "{",
    "null",
    '{"files":null}',
    '{"body":"a","to":"x","subject":"","files":[null]}',
  ]) {
    await page.evaluate((value) => {
      const key = Object.keys(sessionStorage).find((key) =>
        key.startsWith("bareed.draft.v1."),
      )!;
      sessionStorage.setItem(key, value);
    }, data);
    await page.reload();
    await expect(page.getByText("Trip plans")).toBeVisible();
    await expect(button(page, "Recover draft")).toHaveCount(0);
  }
  expect(sends(provider)).toHaveLength(0);
});

test("production CSP permits the personal login frame and limits the redirect bridge", async ({
  page,
  request,
}) => {
  const provider = await outlook(page);
  await login(page);
  const bridge = await request.get("/redirect.html");
  const html = await bridge.text();
  expect(html).toContain("Content-Security-Policy");
  expect(html).toContain("script-src 'self'");
  expect(html).toContain("base-uri 'none'");
  await page.route("https://login.live.com/probe", (route) =>
    route.fulfill({ body: "Synthetic sign-in", contentType: "text/html" }),
  );
  await page.evaluate(() => {
    const frame = document.createElement("iframe");
    frame.src = "https://login.live.com/probe";
    document.body.append(frame);
  });
  await expect(
    page
      .frameLocator("iframe[src='https://login.live.com/probe']")
      .getByText("Synthetic sign-in"),
  ).toBeVisible();
  expect(provider.unexpected).toEqual([]);
});

for (const error of ["interaction_required", "temporarily_unavailable"]) {
  test("silent token renewal handles " + error, async ({ page }) => {
    const provider = await outlook(page);
    await login(page);
    await expect(button(page, "Projects")).toBeVisible();
    provider.refreshError = error;
    await page.evaluate(() => {
      for (const key of Object.keys(sessionStorage)) {
        if (key.includes("accesstoken")) sessionStorage.removeItem(key);
      }
    });
    await page.reload();
    const list = page.locator(".list-pane");
    await expect(
      list.getByRole("button", {
        name:
          error === "interaction_required" ? "Sign in with Microsoft" : "Retry",
      }),
    ).toBeVisible();
  });
}

test("a stalled attachment times out without losing the reader", async ({
  page,
}) => {
  await outlook(page);
  await login(page);
  await page.getByText("Trip plans").click();
  const file = page.getByRole("button", { name: /plan.txt/ });
  await expect(file).toBeVisible();
  await page.evaluate(() => {
    const timeout = AbortSignal.timeout.bind(AbortSignal);
    AbortSignal.timeout = () => timeout(50);
  });
  await page.route("**/attachments/file/$value", async (route) => {
    await new Promise((resolve) => setTimeout(resolve, 300));
    await route.fulfill({ body: "late" });
  });
  await file.click();
  await expect(page.getByRole("alert")).toContainText("Download failed");
  await expect(file).toBeEnabled();
});

const cc = (page: Page) => page.getByLabel("Cc", { exact: true });
const bcc = (page: Page) => page.getByLabel("Bcc", { exact: true });
const people = (...names: string[]) =>
  names.map((name) => ({ emailAddress: { address: name + "@example.test" } }));
const posts = (provider: Awaited<ReturnType<typeof outlook>>) =>
  provider.calls.filter((request) => request.method() === "POST");
async function copied(page: Page) {
  await compose(page);
  await cc(page).fill("copy@example.test");
  await bcc(page).fill("hidden@example.test");
}
// Rewrites the saved draft into what an earlier release would have stored.
const saveLegacy = (page: Page) =>
  page.evaluate(() => {
    const key = Object.keys(sessionStorage).find((key) =>
      key.startsWith("bareed.draft.v1."),
    )!;
    const draft = JSON.parse(sessionStorage.getItem(key)!);
    delete draft.cc;
    delete draft.bcc;
    sessionStorage.setItem(key, JSON.stringify(draft));
  });

test("Cc and Bcc survive a reload and reach Outlook in their own fields", async ({
  page,
}, info) => {
  const provider = await outlook(page);
  await login(page);
  await copied(page);
  await cc(page).fill("copy@example.test, second@example.test");
  await page.reload();
  // Only the editor itself may show a hidden recipient.
  await expect(button(page, "Recover draft")).toBeVisible();
  await expect(page.locator("body")).not.toContainText("hidden@example.test");
  await button(page, "Recover draft").click();
  await expect(cc(page)).toHaveValue(
    /^copy@example\.test, ?second@example\.test$/,
  );
  await expect(bcc(page)).toHaveValue("hidden@example.test");
  await page.screenshot({ path: info.outputPath("copies.png") });
  expect(posts(provider)).toHaveLength(0);
  await send(page);
  await expect(page.getByText("Confirmed in Sent")).toBeVisible();
  await expect(page.locator("body")).not.toContainText("hidden@example.test");
  expect(posts(provider)[0].postDataJSON()).toMatchObject({
    toRecipients: people("friend"),
    ccRecipients: people("copy", "second"),
    bccRecipients: people("hidden"),
  });
  expect(sends(provider)).toHaveLength(1);
});

test("Sent list and reader hide Bcc even when Outlook returns it", async ({
  page,
}) => {
  const provider = await outlook(page);
  provider.showSentCopy = true;
  await login(page);
  await page.locator(".rail").getByRole("button", { name: /Sent/ }).click();
  const list = page.locator(".list-pane");
  await expect(list).toContainText("friend@example.test");
  await expect(list).not.toContainText(/hidden@example\.test|Private copy/);
  await list.getByText("Sent itinerary").click();
  const reader = page.locator(".reading-pane");
  await expect(reader).toContainText("friend@example.test");
  await expect(reader).not.toContainText(/hidden@example\.test|Private copy/);
});

test("a hidden recipient cannot also appear in To or Cc", async ({ page }) => {
  const provider = await outlook(page);
  await login(page);
  await copied(page);
  for (const visible of ["Friend", "COPY"]) {
    await bcc(page).fill(`hidden@example.test, ${visible}@example.test`);
    await send(page);
    await expect(page.getByRole("status")).toHaveText(
      "Remove the duplicate address from Bcc or from To and Cc.",
    );
    expect(posts(provider)).toHaveLength(0);
  }
  await bcc(page).fill("hidden@example.test");
  await send(page);
  await expect(page.getByText("Confirmed in Sent")).toBeVisible();
  expect(sends(provider)).toHaveLength(1);
});

test("a reply starts without copies and sends only the ones added", async ({
  page,
}) => {
  const provider = await outlook(page);
  await login(page);
  await page.getByText("Trip plans").click();
  for (const copies of [false, true]) {
    await button(page, "Reply").click();
    await expect(to(page)).toHaveValue("family@example.test");
    await expect(cc(page)).toHaveValue("");
    await expect(bcc(page)).toHaveValue("");
    if (copies) {
      await cc(page).fill("copy@example.test");
      await bcc(page).fill("hidden@example.test");
    }
    await body(page).fill("Thanks");
    await send(page);
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await expect(page.getByText("Confirmed in Sent")).toBeVisible();
    const replies = posts(provider).filter((r) =>
      r.url().endsWith("/createReply"),
    );
    expect(replies).toHaveLength(copies ? 2 : 1);
    const { message } = replies.at(-1)!.postDataJSON();
    expect(message.toRecipients).toEqual(people("family"));
    expect(message.ccRecipients).toEqual(copies ? people("copy") : []);
    expect(message.bccRecipients).toEqual(copies ? people("hidden") : []);
    await page
      .locator(".rail")
      .getByRole("button", { name: /^Inbox(?: \d+)?$/ })
      .click();
    await page.getByText("Trip plans").click();
  }
  expect(sends(provider)).toHaveLength(2);
});

test("invalid Cc or Bcc addresses stop before Outlook without being repeated", async ({
  page,
}) => {
  const provider = await outlook(page);
  await login(page);
  await compose(page);
  for (const field of [cc(page), bcc(page)]) {
    for (const invalid of ["bad", "a@b.test,", "a@b.test,,hidden@d.test"]) {
      await field.fill(invalid);
      await send(page);
      await expect(page.getByRole("status")).toHaveText(
        "Enter valid recipients and a message.",
      );
    }
    await field.fill("");
  }
  await to(page).fill("");
  await bcc(page).fill("hidden@example.test");
  await send(page);
  await expect(page.getByRole("status")).toHaveText(
    "Enter valid recipients and a message.",
  );
  expect(posts(provider)).toHaveLength(0);
});

for (const [name, changed] of Object.entries({
  "an added Cc": { ccRecipients: people("copy", "other") },
  "an added Bcc": { bccRecipients: people("hidden", "other") },
  "a replaced Bcc": { bccRecipients: people("other") },
  "a dropped Cc": { ccRecipients: [] },
  "a dropped Bcc": { bccRecipients: [] },
  "an unreported Bcc": { bccRecipients: undefined },
  "a Bcc exposed in Cc": {
    ccRecipients: people("copy", "hidden"),
    bccRecipients: [],
  },
  "To and Cc swapped": {
    toRecipients: people("copy"),
    ccRecipients: people("friend"),
  },
})) {
  test(
    name + " on the Outlook draft blocks the first send and a retry",
    async ({ page }) => {
      const provider = await outlook(page);
      await login(page);
      await copied(page);
      provider.serverRecipients = changed;
      await send(page);
      const status = page.getByRole("status");
      await expect(status).toHaveText(/Couldn’t prepare mail/);
      await expect(status).not.toContainText("@");
      expect(sends(provider)).toHaveLength(0);

      // Reach a definite rejection, then change the draft without a new revision.
      provider.serverRecipients = {};
      provider.sendStatus = 400;
      await send(page);
      await expect(status).toHaveText(/Message not sent/);
      const before = posts(provider).length;
      provider.serverRecipients = changed;
      provider.sendStatus = 202;
      await send(page);
      await expect(status).toHaveText(/Couldn’t prepare mail/);
      expect(posts(provider)).toHaveLength(before);
      expect(sends(provider)).toHaveLength(1);
    },
  );
}

test("a rejected send retries the same copies, and editing Bcc makes a new draft", async ({
  page,
}) => {
  const provider = await outlook(page);
  provider.sendStatus = 400;
  await login(page);
  await copied(page);
  await send(page);
  await expect(page.getByText(/Message not sent/)).toBeVisible();
  await page.reload();
  await button(page, "Recover draft").click();
  await expect(bcc(page)).toHaveValue("hidden@example.test");
  const created = () =>
    posts(provider).filter((r) => r.url().endsWith("/me/messages"));
  await send(page);
  await expect.poll(() => sends(provider).length).toBe(2);
  await expect(bcc(page)).toBeEditable();
  expect(created()).toHaveLength(1);
  await bcc(page).fill("");
  await expect(page.getByText(/earlier copy/)).toBeVisible();
  provider.sendStatus = 202;
  await send(page);
  await expect(page.getByText("Confirmed in Sent")).toBeVisible();
  expect(created()).toHaveLength(2);
  expect(created()[1].postDataJSON()).toMatchObject({
    ccRecipients: people("copy"),
    bccRecipients: [],
  });
  expect(sends(provider)).toHaveLength(3);
});

test("an uncertain send with copies stays locked after a reload", async ({
  page,
}) => {
  const provider = await outlook(page);
  provider.loseSend = true;
  provider.confirmed = false;
  await login(page);
  await copied(page);
  await send(page);
  await expect(button(page, "Check Sent")).toBeEnabled({ timeout: 8000 });
  await page.reload();
  await button(page, "Recover draft").click();
  await expect(cc(page)).toHaveValue("copy@example.test");
  await expect(bcc(page)).toHaveValue("hidden@example.test");
  for (const field of [to(page), cc(page), bcc(page)])
    await expect(field).toBeDisabled();
  await expect(button(page, "Send")).toHaveCount(0);
  provider.confirmed = true;
  await button(page, "Check Sent").click();
  await expect(page.getByText("Confirmed in Sent")).toBeVisible();
  expect(sends(provider)).toHaveLength(1);
});

test("a draft saved before Cc and Bcc existed recovers and can gain copies", async ({
  page,
}) => {
  const provider = await outlook(page);
  await login(page);
  await compose(page);
  await saveLegacy(page);
  await page.reload();
  await button(page, "Recover draft").click();
  await expect(body(page)).toHaveValue("Travel details");
  await expect(page.getByText("map.txt")).toBeVisible();
  await expect(cc(page)).toHaveValue("");
  await expect(bcc(page)).toHaveValue("");
  await bcc(page).fill("hidden@example.test");
  await send(page);
  await expect(page.getByText("Confirmed in Sent")).toBeVisible();
  expect(posts(provider)[0].postDataJSON()).toMatchObject({
    ccRecipients: [],
    bccRecipients: people("hidden"),
  });
});

test("an earlier release's rejected draft retries without a second copy", async ({
  page,
}) => {
  const provider = await outlook(page);
  provider.sendStatus = 400;
  await login(page);
  await compose(page);
  await send(page);
  await expect(page.getByText(/Message not sent/)).toBeVisible();
  await saveLegacy(page);
  await page.reload();
  await button(page, "Recover draft").click();
  provider.sendStatus = 202;
  await send(page);
  await expect(page.getByText("Confirmed in Sent")).toBeVisible();
  expect(
    posts(provider).filter((r) => r.url().endsWith("/me/messages")),
  ).toHaveLength(1);
  expect(sends(provider)).toHaveLength(2);
});

test("an earlier release's uncertain send stays locked", async ({ page }) => {
  const provider = await outlook(page);
  provider.sendStatus = 503;
  await login(page);
  await compose(page);
  await send(page);
  await expect(button(page, "Check Sent")).toBeEnabled();
  await saveLegacy(page);
  await page.reload();
  await button(page, "Recover draft").click();
  await expect(body(page)).toHaveValue("Travel details");
  await expect(bcc(page)).toBeDisabled();
  await expect(button(page, "Send")).toHaveCount(0);
  await button(page, "Check Sent").click();
  await expect(page.getByText("Confirmed in Sent")).toBeVisible();
  expect(sends(provider)).toHaveLength(1);
});

test("Arabic Cc and Bcc fields fit a phone", async ({ page }, info) => {
  const provider = await outlook(page);
  await login(page);
  await page.getByText("Trip plans").click();
  await button(page, "العربية").click();
  await page.setViewportSize({ width: 375, height: 667 });
  await button(page, "رد").click();
  await page.getByLabel("نسخة", { exact: true }).fill("copy@example.test");
  await page
    .getByLabel("نسخة مخفية", { exact: true })
    .fill("hidden@example.test");
  await page.getByLabel("نص الرسالة").fill("شكرًا");
  await page.screenshot({ path: info.outputPath("arabic-copies.png") });
  await expect(button(page, "إرسال")).toBeInViewport();
  await button(page, "إرسال").click();
  await expect(page.getByText("تم التأكيد في المرسل")).toBeVisible();
  expect(posts(provider)[0].postDataJSON().message).toMatchObject({
    ccRecipients: people("copy"),
    bccRecipients: people("hidden"),
  });
});
