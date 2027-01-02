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
async function start(
  page: Page,
  nested: Provider["nested"],
  extra: Record<string, string> = {},
) {
  const provider = await outlook(page);
  provider.extraFolders = extra;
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

const inside = (page: Page, name: string) =>
  page.getByRole("list", { name: "Folders in " + name, exact: true });
// The names directly inside one open folder, in order.
const names = (page: Page, name: string) =>
  inside(page, name).locator(":scope > li > .folder-row bdi");
const title = (page: Page) => page.locator(".list-title");
// A refresh that has finished reading every open folder.
async function refresh(page: Page) {
  const listed = page.waitForResponse((r) =>
    /\/mailFolders\?.*skip=/.test(r.url()),
  );
  await button(page, "Refresh").click();
  await (await listed).finished();
  await expect(rail(page).getByRole("status")).toHaveCount(0);
}
const teams = (letters: string) =>
  Object.fromEntries(
    [...letters].map((c) => [
      "Sub" + c,
      { parent: "Projects", name: "Team " + c },
    ]),
  );

test("open folders that trade places never hold each other", async ({
  page,
}) => {
  const errors: Error[] = [];
  page.on("pageerror", (error) => errors.push(error));
  const own = {
    InA: { parent: "A", name: "Alpha notes" },
    InB: { parent: "B", name: "Beta notes" },
  };
  const provider = await start(
    page,
    { ...own, B: { parent: "A", name: "Beta" } },
    { A: "Alpha" },
  );
  await button(page, "Folders in Alpha").click();
  await button(page, "Folders in Beta").click();
  await expect(names(page, "Alpha")).toHaveText(["Alpha notes", "Beta"]);
  await expect(names(page, "Beta")).toHaveText(["Beta notes"]);
  await button(page, "Beta notes").click();
  await expect(title(page)).toHaveText("Alpha › Beta › Beta notes");

  // Beta goes to the top and takes Alpha in. Both stay open.
  const before = opened(provider).length;
  provider.extraFolders = { B: "Beta" };
  provider.nested = { ...own, A: { parent: "B", name: "Alpha" } };
  await refresh(page);
  await expect(names(page, "Beta")).toHaveText(["Beta notes", "Alpha"]);
  await expect(names(page, "Alpha")).toHaveText(["Alpha notes"]);
  await expect(button(page, "Alpha")).toHaveCount(1);
  await expect(button(page, "Beta")).toHaveCount(1);
  await expect(title(page)).toHaveText("Beta › Beta notes");
  expect(opened(provider).slice(before)).toEqual(["B", "A"]);

  // Then both go into Projects and trade places there.
  provider.extraFolders = {};
  provider.nested = {
    ...own,
    A: { parent: "Projects", name: "Alpha" },
    B: { parent: "A", name: "Beta" },
  };
  await refresh(page);
  await button(page, "Folders in Projects").click();
  await expect(names(page, "Alpha")).toHaveText(["Alpha notes", "Beta"]);
  await expect(names(page, "Beta")).toHaveText(["Beta notes"]);
  provider.nested = {
    ...own,
    B: { parent: "Projects", name: "Beta" },
    A: { parent: "B", name: "Alpha" },
  };
  await refresh(page);
  await expect(names(page, "Projects")).toHaveText(["Beta"]);
  await expect(names(page, "Beta")).toHaveText(["Beta notes", "Alpha"]);
  await expect(names(page, "Alpha")).toHaveText(["Alpha notes"]);
  await expect(title(page)).toHaveText("Projects › Beta › Beta notes");
  await expect(rail(page).getByRole("alert")).toHaveCount(0);
  expect(errors).toEqual([]);
  expect(provider.unexpected).toEqual([]);
});

test("a folder chosen on a later page keeps its row and path after a refresh", async ({
  page,
}) => {
  const provider = await start(page, teams("ABCDEFGH"));
  provider.childPageSize = 2;
  const list = inside(page, "Projects").getByRole("listitem");
  const chosen = button(page, "Team E");
  await button(page, "Folders in Projects").click();
  for (const count of [2, 4]) {
    await expect(list).toHaveCount(count);
    await button(page, "More folders").click();
  }
  await expect(list).toHaveCount(6);
  await chosen.click();
  await expect(page.getByText("Mail in SubE")).toBeVisible();

  // As many pages as before, and no more.
  let before = opened(provider).length;
  await refresh(page);
  await expect(title(page)).toHaveText("Projects › Team E");
  await expect(chosen).toHaveAttribute("aria-current", "true");
  await expect(list).toHaveCount(6);
  await expect.poll(() => opened(provider).length).toBe(before + 3);
  await expect(button(page, "More folders")).toBeVisible();
  expect(opened(provider)).toHaveLength(before + 3);

  // New folders push it one page further.
  provider.nested = teams("XYABCDEFGH");
  before = opened(provider).length;
  await refresh(page);
  await expect(list).toHaveCount(8);
  await expect(chosen).toHaveAttribute("aria-current", "true");
  await expect(title(page)).toHaveText("Projects › Team E");
  expect(opened(provider)).toHaveLength(before + 4);

  // Closed, nothing inside is read, and the path still comes from Outlook.
  await button(page, "Folders in Projects").click();
  provider.nested.SubE.name = "Team Echo";
  before = opened(provider).length;
  await refresh(page);
  await expect(title(page)).toHaveText("Projects › Team Echo");
  expect(opened(provider)).toHaveLength(before);
});

test("a refresh reads at most ten pages and still names the chosen folder", async ({
  page,
}) => {
  const provider = await start(page, teams("ABCDEFGHIJKL"));
  provider.childPageSize = 1;
  const list = inside(page, "Projects").getByRole("listitem");
  await button(page, "Folders in Projects").click();
  for (let count = 1; count < 12; count++) {
    await expect(list).toHaveCount(count);
    await button(page, "More folders").click();
  }
  await button(page, "Team L").click();
  await expect(page.getByText("Mail in SubL")).toBeVisible();
  let before = opened(provider).length;
  await refresh(page);
  await expect(list).toHaveCount(10);
  await expect(title(page)).toHaveText("Projects › Team L");
  expect(opened(provider)).toHaveLength(before + 10);
  // Its row returns with the pages that hold it.
  await button(page, "More folders").click();
  await expect(list).toHaveCount(11);
  await button(page, "More folders").click();
  await expect(button(page, "Team L")).toHaveAttribute("aria-current", "true");

  // Looking for a folder that has gone stops at the same limit.
  delete provider.nested.SubL;
  provider.gone = ["SubL"];
  before = opened(provider).length;
  await refresh(page);
  await expect(title(page)).toHaveText("Inbox");
  expect(opened(provider)).toHaveLength(before + 10);
  await expect(button(page, "Team L")).toHaveCount(0);
});

test("a chosen folder is followed where it moves and left when it is gone", async ({
  page,
}) => {
  const provider = await start(page, {
    ...teams("AB"),
    Deep: { parent: "SubB", name: "Deep" },
  });
  await button(page, "Folders in Projects").click();
  await button(page, "Folders in Team B").click();
  await button(page, "Deep").click();
  await expect(title(page)).toHaveText("Projects › Team B › Deep");

  // The folder above it moves into one that is closed.
  provider.nested.SubB.parent = "archive";
  const calls = provider.calls.length;
  await refresh(page);
  await expect(title(page)).toHaveText("Archive › Team B › Deep");
  // Looked up once, after the open folders were read again without it.
  const paths = provider.calls
    .slice(calls)
    .map((r) => new URL(r.url()).pathname.split("/mailFolders/")[1]);
  expect(paths.filter((p) => p === "f-Deep")).toHaveLength(1);
  expect(paths.indexOf("f-Deep")).toBeGreaterThan(
    paths.indexOf("f-Projects/childFolders"),
  );
  await expect(names(page, "Projects")).toHaveText(["Team A"]);
  await expect(button(page, "Deep")).toHaveCount(0);
  await expect(page.getByText("Mail in Deep")).toBeVisible();
  // Outlook keeps the ID of a folder in Deleted Items.
  provider.nested.Deep.parent = "deleteditems";
  await refresh(page);
  await expect(title(page)).toHaveText("Deleted › Deep");

  // Without an answer, only the name is certain.
  await page.context().route(
    /\/mailFolders\/f-Deep\?/,
    (route) =>
      route.fulfill({
        status: 500,
        json: {},
        headers: { "access-control-allow-origin": "*" },
      }),
    { times: 1 },
  );
  await refresh(page);
  await expect(title(page)).toHaveText("Deep");

  delete provider.nested.Deep;
  provider.gone = ["Deep"];
  await refresh(page);
  await expect(title(page)).toHaveText("Inbox");
  await expect(page.getByText("Trip plans").first()).toBeVisible();
  await expect(
    rail(page).locator('.folder-item[aria-current="true"]'),
  ).toHaveText(/Inbox/);
});

test("a nested folder's message opens, and search gives the folder back", async ({
  page,
}) => {
  const provider = await start(page, years());
  const nested = button(page, "2027");
  const search = page.getByRole("searchbox");
  const results = async () => {
    await search.fill("summer");
    await search.press("Enter");
    await expect(page.getByText("Search result", { exact: true })).toBeVisible();
    await expect(title(page)).toHaveText("Search results");
    await expect(nested).toHaveAttribute("aria-current", "false");
  };
  await button(page, "Folders in Projects").click();
  await nested.click();
  await page.getByText("Mail in P27").click();
  await expect(page.getByText(/Travel notes/)).toBeVisible();
  await expect(title(page)).toHaveText("Projects › 2027");

  await results();
  await expect(page.getByText(/Travel notes/)).toHaveCount(0);
  await button(page, "Clear search").click();
  await expect(page.getByText("Mail in P27")).toBeVisible();
  await expect(title(page)).toHaveText("Projects › 2027");
  await expect(nested).toHaveAttribute("aria-current", "true");
  await page.locator(".folder-list .folder-item", { hasText: "Inbox" }).click();
  await expect(page.getByText("Trip plans").first()).toBeVisible();
  await nested.click();
  await expect(page.getByText("Mail in P27")).toBeVisible();

  // Gone during a search: the results stay, and Inbox is behind them.
  await results();
  delete provider.nested.P27;
  provider.gone = ["P27"];
  await refresh(page);
  await expect(nested).toHaveCount(0);
  await expect(title(page)).toHaveText("Search results");
  await button(page, "Clear search").click();
  await expect(title(page)).toHaveText("Inbox");
  await expect(page.getByText("Trip plans").first()).toBeVisible();
  expect(provider.unexpected).toEqual([]);
});

for (const change of ["deleted", "deleted during a search", "moved"] as const)
  test(`one refresh is enough when the only folder inside another is ${change}`, async ({
    page,
  }) => {
    const provider = await start(page, years());
    await button(page, "Folders in Projects").click();
    await button(page, "Folders in 2027").click();
    await button(page, "Trips").click();
    await expect(page.getByText("Mail in Trips")).toBeVisible();
    await expect(title(page)).toHaveText("Projects › 2027 › Trips");
    const searching = change === "deleted during a search";
    if (searching) {
      await page.getByRole("searchbox").fill("summer");
      await page.getByRole("searchbox").press("Enter");
      await expect(title(page)).toHaveText("Search results");
    }

    if (change === "moved") provider.nested.Trips.parent = "archive";
    else {
      delete provider.nested.Trips;
      provider.gone = ["Trips"];
    }
    const before = opened(provider).length;
    await refresh(page);
    // 2027 stays, with nothing left to open.
    await expect(button(page, "Folders in 2027")).toHaveCount(0);
    await expect(button(page, "Trips")).toHaveCount(0);
    await expect(button(page, "2027")).toBeVisible();
    if (change === "moved") {
      await expect(title(page)).toHaveText("Archive › Trips");
      await expect(page.getByText("Mail in Trips")).toBeVisible();
      await expect(button(page, "Folders in Archive")).toHaveAttribute(
        "aria-expanded",
        "false",
      );
    } else {
      if (searching) {
        await expect(title(page)).toHaveText("Search results");
        await expect(
          page.getByText("Search result", { exact: true }),
        ).toBeVisible();
        await button(page, "Clear search").click();
      }
      await expect(title(page)).toHaveText("Inbox");
      await expect(page.getByText("Trip plans").first()).toBeVisible();
      await expect(
        page.locator('.folder-list .folder-item[aria-current="true"]'),
      ).toHaveText(/Inbox/);
    }
    expect(opened(provider).slice(before)).toEqual(["Projects"]);
    expect(provider.unexpected).toEqual([]);
  });

test("refreshes never have more than three folder lists on the way", async ({
  page,
}) => {
  const letters = ["A", "B", "C", "D", "E"];
  const contents = (age: string) =>
    Object.fromEntries(
      letters.map((c) => ["In" + c, { parent: c, name: `${age} ${c}` }]),
    );
  const provider = await start(
    page,
    contents("Old"),
    Object.fromEntries(letters.map((c) => [c, "Team " + c])),
  );
  const release: Record<string, () => void> = {};
  for (const c of ["A", "B", "C"])
    provider.holdChildren[c] = new Promise((resolve) => {
      release[c] = () => resolve();
    });
  provider.childAnswers.A = 500;
  for (const c of letters) await button(page, "Folders in Team " + c).click();
  await expect.poll(() => opened(provider)).toEqual(["A", "B", "C"]);

  // From here on answers are new and quick, but for one that fails.
  provider.holdChildren = {};
  provider.childAnswers = { D: 500 };
  provider.nested = contents("New");
  for (const name of ["Once", "Twice"]) {
    provider.projectName = name;
    await button(page, "Refresh").click();
    await expect(button(page, name)).toBeVisible();
  }
  expect(opened(provider)).toEqual(["A", "B", "C"]);
  expect(provider.childrenWaiting).toBe(3);

  // One old answer, a failure nobody waits for, makes room for the whole queue.
  release.A();
  const alert = rail(page).getByRole("alert");
  for (const c of ["A", "B", "C", "E"])
    await expect(names(page, "Team " + c)).toHaveText(["New " + c]);
  await expect(alert).toHaveCount(1);
  expect(opened(provider).slice(3)).toEqual(letters);
  expect(provider.childrenWaiting).toBe(2);

  const late = ["B", "C"].map((c) =>
    page.waitForResponse((r) => r.url().includes(`f-${c}/childFolders`)),
  );
  release.B();
  release.C();
  for (const response of late) await (await response).finished();
  provider.childAnswers = {};
  await alert.getByRole("button", { name: "Retry" }).click();
  for (const c of letters)
    await expect(names(page, "Team " + c)).toHaveText(["New " + c]);
  await expect(alert).toHaveCount(0);
  expect(provider.childrenPeak).toBe(3);
  expect(provider.childrenWaiting).toBe(0);
  expect(provider.unexpected).toEqual([]);
});
