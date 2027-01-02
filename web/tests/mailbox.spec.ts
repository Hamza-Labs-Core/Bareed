import { expect } from "@playwright/test";
import { login, outlook, test } from "./outlook";

test("unconfigured build stays disconnected", async ({ page }, info) => {
  const provider = await outlook(page, false);
  await page.goto("/");
  await expect(page.getByText(/not configured/i)).toBeVisible();
  await expect
    .poll(() =>
      page
        .locator(".brand-logo")
        .evaluate((img: HTMLImageElement) => img.naturalWidth),
    )
    .toBeGreaterThan(0);
  await expect(
    page.getByRole("button", { name: "Sign in with Microsoft" }),
  ).toBeDisabled();
  await page.screenshot({ path: info.outputPath("setup.png") });
  expect(provider.unexpected).toEqual([]);
  expect(provider.calls).toHaveLength(0);
});

test("consent denied never opens the mailbox", async ({ page }) => {
  const provider = await outlook(page);
  provider.deny = true;
  await page.goto("/");
  await page.getByRole("button", { name: "Sign in with Microsoft" }).click();
  await expect(page.getByText(/sign-in failed/i)).toBeVisible();
  expect(provider.calls).toHaveLength(0);
});

test("a blank editor can be abandoned and Reply never reuses an unrelated draft", async ({
  page,
}, info) => {
  const provider = await outlook(page);
  await login(page);
  const close = page.getByRole("button", { name: "Close", exact: true });
  const reply = page.getByRole("button", { name: "Reply", exact: true });
  const compose = page.getByRole("button", { name: "New message" });
  await compose.click();
  await close.click();
  await page.getByText("Trip plans").click();
  await reply.click();
  await expect(page.getByLabel("To", { exact: true })).toHaveValue(
    "family@example.test",
  );
  await close.click();
  await compose.click();
  await page.getByLabel("To", { exact: true }).fill("someone@example.test");
  await close.click();
  await reply.click();
  await expect(page.getByRole("status")).toHaveText(
    /discard your current draft/,
  );
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await page.getByRole("button", { name: "Recover draft" }).click();
  await expect(page.getByLabel("To", { exact: true })).toHaveValue(
    "someone@example.test",
  );
  await close.click();
  await page.getByRole("button", { name: "العربية" }).click();
  await page.screenshot({ path: info.outputPath("arabic-desktop.png") });
  expect(provider.calls.filter((r) => r.method() === "POST")).toHaveLength(0);
});

test("MSAL redirect, folders, paging, reading text, download, search and sign out", async ({
  page,
}, info) => {
  const provider = await outlook(page);
  await login(page);
  expect(provider.auth.get("scope")?.split(" ")).toEqual(
    expect.arrayContaining(["Mail.ReadWrite", "Mail.Send"]),
  );
  expect(provider.auth.get("code_challenge_method")).toBe("S256");
  expect(provider.auth.get("redirect_uri")).toBe(
    "http://localhost:4173/redirect.html",
  );
  await page.getByRole("button", { name: "Load more" }).click();
  await expect(page.getByText("Earlier mail")).toBeVisible();
  await page.getByText("Trip plans").first().click();
  await expect(page.getByText(/Travel notes <img/)).toBeVisible();
  await page.screenshot({ path: info.outputPath("reader.png") });
  const download = page.waitForEvent("download");
  await page.getByRole("button", { name: /plan.txt/ }).click();
  expect((await download).suggestedFilename()).toBe("plan.txt");
  await page.getByRole("button", { name: /Projects/ }).click();
  await expect(page.getByText("Project notes")).toBeVisible();
  const search = page.getByRole("searchbox");
  await search.fill("summer");
  await search.press("Enter");
  await expect(page.getByText("Search result", { exact: true })).toBeVisible();
  expect(
    provider.calls.some(
      (r) => new URL(r.url()).searchParams.get("$search") === '"summer"',
    ),
  ).toBeTruthy();
  await page.getByRole("button", { name: "Sign out" }).click();
  await expect(
    page.getByRole("button", { name: "Sign in with Microsoft" }),
  ).toBeVisible();
  await page.reload();
  await expect(
    page.getByRole("button", { name: "Sign in with Microsoft" }),
  ).toBeEnabled();
  await expect(page.locator(".app-shell")).toHaveCount(0);
  expect(provider.unexpected).toEqual([]);
});

test("compose recovers local text and file, sends explicitly, checks immutable ID in Sent", async ({
  page,
}, info) => {
  const provider = await outlook(page);
  provider.wrongId = true;
  await login(page);
  await page.getByRole("button", { name: "New message" }).click();
  await page.getByLabel("To", { exact: true }).fill("friend@example.test");
  await page.getByLabel("Subject").fill("Summer trip");
  await page.getByLabel("Message body").fill("Let's go");
  await page.locator('input[type="file"]').setInputFiles({
    name: "notes.txt",
    mimeType: "text/plain",
    buffer: Buffer.from("hello"),
  });
  await expect(page.getByText("notes.txt").first()).toBeVisible();
  await page.reload();
  await page.getByRole("button", { name: "Recover draft" }).click();
  await expect(page.getByLabel("Message body")).toHaveValue("Let's go");
  await expect(page.getByText("notes.txt").first()).toBeVisible();
  await page.screenshot({ path: info.outputPath("compose.png") });
  const posts = () => provider.calls.filter((r) => r.method() === "POST");
  expect(posts()).toHaveLength(0);
  await page.getByRole("button", { name: "Send", exact: true }).click();
  await expect(page.getByRole("button", { name: "Check Sent" })).toBeEnabled();
  expect(
    posts().map((r) => decodeURIComponent(new URL(r.url()).pathname)),
  ).toEqual([
    "/v1.0/me/messages",
    "/v1.0/me/messages/draft+1=/attachments",
    "/v1.0/me/messages/draft+1=/send",
  ]);
  expect(posts()[0].postDataJSON()).toMatchObject({
    subject: "Summer trip",
    body: { content: "Let's go" },
  });
  expect(posts()[1].postDataJSON()).toMatchObject({
    name: "notes.txt",
    contentBytes: "aGVsbG8=",
  });
  await expect(page.getByText("Confirmed in Sent")).toHaveCount(0);
  provider.wrongId = false;
  await page.getByRole("button", { name: "Check Sent" }).click();
  await expect(page.getByText("Confirmed in Sent")).toBeVisible();
  expect(posts()).toHaveLength(3);
  await page.reload();
  await expect(page.getByText("Trip plans").first()).toBeVisible();
  await expect(page.getByRole("button", { name: "Recover draft" })).toHaveCount(
    0,
  );
});

test("reply respects Reply-To, lost send response survives reload without retry", async ({
  page,
}) => {
  const provider = await outlook(page);
  provider.loseSend = true;
  provider.confirmed = false;
  await login(page);
  await page.getByText("Trip plans").first().click();
  await page.getByRole("button", { name: "Reply", exact: true }).click();
  await expect(page.getByLabel("To", { exact: true })).toHaveValue(
    "family@example.test",
  );
  await page.getByLabel("Message body").fill("Thanks");
  await page.getByRole("button", { name: "Send", exact: true }).click();
  await expect(page.getByRole("button", { name: "Check Sent" })).toBeEnabled();
  await page.reload();
  await page.getByRole("button", { name: "Recover draft" }).click();
  await expect(
    page.getByRole("button", { name: "Send", exact: true }),
  ).toHaveCount(0);
  provider.confirmed = true;
  await page.getByRole("button", { name: "Check Sent" }).click();
  await expect(page.getByText("Confirmed in Sent")).toBeVisible();
  const posts = provider.calls.filter((r) => r.method() === "POST");
  expect(posts).toHaveLength(2);
  expect(posts[0].url()).toContain("/createReply");
  expect(
    posts[0].postDataJSON().message.toRecipients[0].emailAddress.address,
  ).toBe("family@example.test");
});

test("changing the language loads nothing again", async ({ page }) => {
  const provider = await outlook(page);
  await login(page);
  const named = (name: string) =>
    page.getByRole("button", { name, exact: true });
  await expect(named("Projects")).toBeVisible();
  const before = provider.calls.length;
  // A reload would show this folder and move what is below the list.
  provider.extraFolders = { Late: "Late" };
  await named("العربية").click();
  await expect(page.locator("html")).toHaveAttribute("dir", "rtl");
  await named("English").click();
  await expect(page.locator("html")).toHaveAttribute("dir", "ltr");
  await page.getByText("Trip plans").first().click();
  await expect(page.getByText(/Travel notes/)).toBeVisible();
  // Only the message that was opened.
  const paths = provider.calls
    .slice(before)
    .map((r) => decodeURIComponent(new URL(r.url()).pathname));
  expect(paths.filter((path) => !/\/messages\/msg\+1=/.test(path))).toEqual([]);
  await expect(named("Late")).toHaveCount(0);
});

test("errors are private and recoverable, Arabic navigation fits phones", async ({
  page,
}, info) => {
  const provider = await outlook(page);
  provider.failList = true;
  await page.goto("/");
  await page.getByRole("button", { name: "Sign in with Microsoft" }).click();
  await expect(page.getByRole("button", { name: "Retry" })).toBeVisible();
  await expect(page.getByText("private diagnostic")).toHaveCount(0);
  provider.failList = false;
  await page.getByRole("button", { name: "Retry" }).click();
  await page.getByRole("button", { name: "العربية" }).click();
  await expect(page.locator("html")).toHaveAttribute("dir", "rtl");
  await page.setViewportSize({ width: 390, height: 844 });
  await page.getByText("Trip plans").first().click();
  await expect(page.getByText(/Travel notes/)).toBeVisible();
  await page.screenshot({ path: info.outputPath("arabic-mobile.png") });
  await page.getByRole("button", { name: "رجوع" }).click();
  await page.getByRole("button", { name: "القائمة" }).click();
  await page.getByRole("button", { name: /المرسل/ }).click();
  await expect(page.getByText("لا توجد رسائل")).toBeVisible();
});

test("a matching Sent copy is confirmed immediately on a narrow English screen", async ({
  page,
}, info) => {
  const provider = await outlook(page);
  await page.setViewportSize({ width: 375, height: 720 });
  await login(page);
  await page.getByText("Trip plans").click();
  await page.getByRole("button", { name: "Reply", exact: true }).click();
  await page.getByLabel("Message body").fill("See you there");
  await page.screenshot({ path: info.outputPath("mobile-reply.png") });
  await page.getByRole("button", { name: "Send", exact: true }).click();
  await expect(page.getByText("Confirmed in Sent")).toBeVisible();
  await expect(page.getByRole("heading", { name: "Sent" })).toBeVisible();
  expect(provider.calls.filter((r) => r.url().endsWith("/send"))).toHaveLength(
    1,
  );
});

test("file size, local quota and provider upload errors never cause a send", async ({
  page,
}) => {
  const provider = await outlook(page);
  await login(page);
  await page.getByRole("button", { name: "New message" }).click();
  await page.getByLabel("To", { exact: true }).fill("friend@example.test");
  await page.getByLabel("Message body").fill("Travel details");
  const picker = page.locator('input[type="file"]');
  await picker.setInputFiles({
    name: "too-big.txt",
    mimeType: "text/plain",
    buffer: Buffer.alloc(2 * 1024 * 1024 + 1),
  });
  await expect(page.getByText(/2 MiB/)).toBeVisible();
  await page.evaluate(() =>
    sessionStorage.setItem("quota", "x".repeat(4500000)),
  );
  await picker.setInputFiles({
    name: "fits.txt",
    mimeType: "text/plain",
    buffer: Buffer.alloc(1024 * 1024),
  });
  await expect(page.getByText(/reduce the size/i)).toBeVisible();
  await page.getByRole("button", { name: "Send", exact: true }).click();
  expect(provider.calls.filter((r) => r.method() === "POST")).toHaveLength(0);
  await page.evaluate(() => sessionStorage.removeItem("quota"));
  provider.failUpload = true;
  await page.getByRole("button", { name: "Send", exact: true }).click();
  await expect(page.getByText(/check Outlook Drafts/i)).toBeVisible();
  expect(provider.calls.some((r) => r.url().endsWith("/send"))).toBe(false);
  await page.reload();
  await page.getByRole("button", { name: "Recover draft" }).click();
  await expect(page.getByLabel("Message body")).toHaveValue("Travel details");
  await expect(page.getByText("fits.txt")).toBeVisible();
});
