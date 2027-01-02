import { expect, type Page } from "@playwright/test";
import { login, outlook, test } from "./outlook";

type Provider = Awaited<ReturnType<typeof outlook>>;
const button = (page: Page, name: string) =>
  page.getByRole("button", { name, exact: true });
const rail = (page: Page) => page.locator(".rail");
const years = () => ({
  P27: { parent: "Projects", name: "2027" },
  A27: { parent: "archive", name: "2027" },
  Trips: { parent: "P27", name: "Trips" },
});
const opened = (provider: Provider) =>
  provider.calls
    .map((r) => /mailFolders\/f-([^/]+)\/childFolders/.exec(r.url())?.[1])
    .filter((id) => id !== undefined);
async function start(page: Page, nested: Provider["nested"]) {
  const provider = await outlook(page);
  provider.nested = nested;
  await login(page);
  await expect(button(page, "Projects")).toBeVisible();
  return provider;
}

for (const t of [
  {
    language: "English",
    inside: "Folders in ",
    archive: "Archive",
    inward: "ArrowRight",
    outward: "ArrowLeft",
  },
  {
    language: "Arabic",
    inside: "المجلدات داخل ",
    archive: "الأرشيف",
    inward: "ArrowLeft",
    outward: "ArrowRight",
  },
] as const)
  test(`folders with one name open their own mail, by mouse and keys, in ${t.language}`, async ({
    page,
  }, info) => {
    const provider = await start(page, years());
    if (t.language === "Arabic") await button(page, "العربية").click();
    const toggle = (name: string) => button(page, t.inside + name);
    const list = (name: string) =>
      page.getByRole("list", { name: t.inside + name, exact: true });
    const title = page.locator(".list-title");
    // Nothing is read before a folder is opened, and leaves have no arrow.
    expect(opened(provider)).toEqual([]);
    await expect(page.locator(".folder-toggle")).toHaveCount(2);
    await expect(toggle("Projects")).toHaveAttribute("aria-expanded", "false");

    await toggle("Projects").click();
    await toggle(t.archive).click();
    await expect(toggle("Projects")).toHaveAttribute("aria-expanded", "true");
    const inProjects = list("Projects").getByRole("button", {
      name: "2027",
      exact: true,
    });
    const inArchive = list(t.archive).getByRole("button", {
      name: "2027",
      exact: true,
    });
    await inArchive.click();
    await expect(page.getByText("Mail in A27")).toBeVisible();
    await expect(title).toHaveText(t.archive + " › 2027");
    await expect(inArchive).toHaveAttribute("aria-current", "true");
    await expect(inProjects).toHaveAttribute("aria-current", "false");
    await inProjects.click();
    await expect(page.getByText("Mail in P27")).toBeVisible();
    await expect(page.getByText("Mail in A27")).toHaveCount(0);
    await expect(title).toHaveText("Projects › 2027");
    await expect(inArchive).toHaveAttribute("aria-current", "false");

    // Keys alone: open, go in, choose, go out, close.
    await inProjects.focus();
    await page.keyboard.press(t.inward);
    const trips = list("2027").getByRole("button", { name: "Trips" });
    await expect(trips).toBeVisible();
    await expect(inProjects).toBeFocused();
    await page.keyboard.press(t.inward);
    await expect(trips).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(page.getByText("Mail in Trips")).toBeVisible();
    await expect(title).toHaveText("Projects › 2027 › Trips");
    await page.screenshot({ path: info.outputPath(`tree-${t.language}.png`) });
    await page.keyboard.press("ArrowUp");
    await expect(inProjects).toBeFocused();
    await page.keyboard.press("ArrowDown");
    await expect(trips).toBeFocused();
    await page.keyboard.press(t.outward);
    await expect(inProjects).toBeFocused();
    await page.keyboard.press(t.outward);
    await expect(trips).toHaveCount(0);
    await expect(inProjects).toBeFocused();
    await page.keyboard.press(t.outward);
    await expect(button(page, "Projects")).toBeFocused();
    await page.keyboard.press("End");
    await expect(inProjects).toBeFocused();
    await page.keyboard.press("Home");
    await expect(
      page.locator(".folder-list .folder-item").first(),
    ).toBeFocused();
    // The closed folder's mail and path stay.
    await expect(title).toHaveText("Projects › 2027 › Trips");
    // Opening one again needs no new request.
    expect(opened(provider).sort()).toEqual(["P27", "Projects", "archive"]);
    await toggle("2027").first().click();
    await expect(trips).toBeVisible();
    expect(opened(provider)).toHaveLength(3);
    expect(provider.calls.every((r) => r.method() === "GET")).toBe(true);
    expect(provider.unexpected).toEqual([]);
  });

test("long lists load one page at a time", async ({ page }) => {
  const provider = await start(
    page,
    Object.fromEntries(
      ["A", "B", "C", "D", "E"].map((c) => [
        "Sub" + c,
        { parent: "Projects", name: "Team " + c },
      ]),
    ),
  );
  provider.childPageSize = 2;
  await button(page, "Folders in Projects").click();
  const list = page.getByRole("list", { name: "Folders in Projects" });
  for (const count of [2, 4, 5]) {
    await expect(list.getByRole("listitem")).toHaveCount(count);
    expect(opened(provider)).toHaveLength(Math.ceil(count / 2));
    if (count < 5) await button(page, "More folders").click();
  }
  await expect(button(page, "More folders")).toHaveCount(0);
});

test("a failed or contradictory list can be retried beside working mail", async ({
  page,
}) => {
  const provider = await start(page, {
    ...years(),
    Veiled: { parent: "sentitems", name: "Veiled", isHidden: true },
  });
  const child = (id: string, parentFolderId: string) => ({
    id,
    displayName: "2027",
    parentFolderId,
    isHidden: false,
    childFolderCount: 0,
  });
  const alert = rail(page).getByRole("alert");
  const nested = rail(page).getByRole("button", { name: "2027", exact: true });
  provider.childAnswers.Projects = 500;
  await button(page, "Folders in Projects").click();
  await expect(alert).toContainText("Couldn’t load mail.");
  for (const answer of [
    { value: null },
    { value: [child("drafts", "f-Projects")] },
    { value: [child("f-P27", "f-archive")] },
    { value: [child("f-Projects", "f-Projects")] },
    { value: [child("f-P27", "f-Projects"), child("f-P27", "f-Projects")] },
  ]) {
    provider.childAnswers.Projects = answer;
    const before = opened(provider).length;
    await rail(page).getByRole("button", { name: "Retry" }).click();
    await expect.poll(() => opened(provider).length).toBe(before + 1);
    await expect(alert).toBeVisible();
    await expect(nested).toHaveCount(0);
  }
  await expect(page.getByText("Trip plans").first()).toBeVisible();
  provider.childAnswers = {};
  await rail(page).getByRole("button", { name: "Retry" }).click();
  await expect(nested).toBeVisible();
  await expect(alert).toHaveCount(0);

  // Hidden folders are counted but not shown.
  await button(page, "Folders in Sent").click();
  await expect(rail(page).getByText("No folders to show")).toBeVisible();

  provider.childAnswers.P27 = 401;
  await button(page, "Folders in 2027").click();
  await expect(alert).toContainText("Session expired");
  await expect(alert.getByRole("button")).toHaveText("Sign in with Microsoft");
  expect(provider.unexpected).toEqual([]);
});

test("an answer from before a refresh can't replace the newer one", async ({
  page,
}) => {
  const provider = await start(page, years());
  let release = () => {};
  provider.holdChildren.Projects = new Promise((resolve) => {
    release = () => resolve();
  });
  await button(page, "Folders in Projects").click();
  await expect.poll(() => opened(provider)).toEqual(["Projects"]);
  await expect(rail(page).getByRole("status")).toHaveText("Loading…");
  delete provider.holdChildren.Projects;
  provider.nested.P27.name = "Renamed";
  await button(page, "Refresh").click();
  await expect(button(page, "Renamed")).toBeVisible();
  const late = page.waitForResponse((r) => r.url().includes("f-Projects/child"));
  release();
  await (await late).finished();
  await expect(button(page, "Renamed")).toBeVisible();
  await expect(rail(page).getByText("2027")).toHaveCount(0);

  // A refresh keeps the chosen folder, by its ID, under its new name.
  await button(page, "Renamed").click();
  provider.nested.P27.name = "Again";
  await button(page, "Refresh").click();
  await expect(page.locator(".list-title")).toHaveText("Projects › Again");
  await expect(button(page, "Again")).toHaveAttribute("aria-current", "true");
  await expect(page.getByText("Mail in P27")).toBeVisible();
});

test("another account never sees folders from a pending answer", async ({
  page,
}) => {
  const provider = await start(page, {
    ...years(),
    Secret: { parent: "Projects", name: "Alex only" },
  });
  await button(page, "Folders in Archive").click();
  await expect(rail(page).getByText("2027")).toBeVisible();
  let release = () => {};
  provider.holdChildren.Projects = new Promise((resolve) => {
    release = () => resolve();
  });
  await button(page, "Folders in Projects").click();
  await expect.poll(() => opened(provider)).toContain("Projects");
  provider.listStatus = 401;
  await button(page, "Refresh").click();
  const expired = page.locator(".list-pane").getByRole("alert");
  await expect(expired).toContainText("Session expired");
  provider.account = "bea";
  provider.listStatus = 200;
  await expired.getByRole("button").click();
  await expect(page.getByText("bea@example.test")).toBeVisible();
  provider.nested = { Own: { parent: "Projects", name: "Bea only" } };
  delete provider.holdChildren.Projects;
  await button(page, "Refresh").click();
  release();
  // Nothing opened by the first account is open or listed for the second.
  await expect(page.locator(".folder-children")).toHaveCount(0);
  await button(page, "Folders in Projects").click();
  await expect(button(page, "Bea only")).toBeVisible();
  await expect(page.getByText("Alex only")).toHaveCount(0);
  await expect(rail(page).getByText("2027")).toHaveCount(0);
  expect(provider.unexpected).toEqual([]);
});

test("folders that can be browsed are still refused by rules", async ({
  page,
}) => {
  await start(page, {
    ...years(),
    Gone: { parent: "deleteditems", name: "Old trips" },
  });
  await button(page, "Folders in Deleted").click();
  await button(page, "Old trips").click();
  await expect(page.getByText("Mail in Gone")).toBeVisible();
  await expect(page.locator(".list-title")).toHaveText("Deleted › Old trips");
  const source = page.getByLabel("Folder to check");
  await button(page, "Rules").click();
  await expect(source).toHaveValue("f-inbox");
  await expect(source.locator('option[value="f-P27"]')).toHaveCount(1);
  await expect(source.locator('option[value="f-Gone"]')).toHaveCount(0);
  await button(page, "Close").click();
  // A folder rules may use is offered first when it is the one on screen.
  await button(page, "Folders in Projects").click();
  await button(page, "2027").click();
  await expect(page.getByText("Mail in P27")).toBeVisible();
  await button(page, "Rules").click();
  await expect(source).toHaveValue("f-P27");
});
