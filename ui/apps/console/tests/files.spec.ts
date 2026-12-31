// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Files page: the volumes a person may read, the files of the open one, and files dropped onto them.
import { expect, test, type Page } from "@playwright/test";
import {
  FILES_PAGE,
  GRANTS,
  ME,
  MY_FILES_LOOKUP,
  MY_FILES_PAGE,
  NO_VOLUMES,
  NOW,
  refusal,
  stubApi,
  type Overrides,
} from "./stubs";
import { fitsEverywhere } from "./widths";

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const LANDING = "/w/acme/files/main/raw/landing";
const FILES_API = `${W}/volumes/vol_landing/files`;

/** The volume is the person's, and nobody else was given anything. */
const ONLY_ME = { json: { owner: { kind: "person", id: ME.id, name: "Asha Rao" }, items: [], warnings: [] } };

async function open(page: Page, path: string, overrides: Overrides = FILES_PAGE) {
  const url = test.info().project.use.baseURL ?? "http://127.0.0.1:4173";
  await page.context().addCookies([{ name: "krishiv_session", value: "s1", url }]);
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}
const places = (page: Page) => page.getByRole("list", { name: "Volumes" });
const files = (page: Page) => page.getByRole("list", { name: "Files" });
const tree = (page: Page) => page.getByRole("complementary", { name: "Data" });

test("lists the volumes of every schema, and opens one as a page of its own", async ({ page }) => {
  await open(page, "/w/acme/files");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Data");
  await expect(places(page).getByRole("listitem")).toHaveText([/landing\s*In main\.raw/, /invoices\s*In main\.sales/]);
  await places(page).getByRole("link", { name: "landing" }).click();
  await expect(page).toHaveURL(new RegExp(`${LANDING}$`));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("landing");
  await expect(page.getByRole("main").getByText("In main.raw", { exact: true })).toBeVisible();
  await expect(files(page)).toContainText("readme.txt");
  await page.getByRole("button", { name: "More actions: landing" }).click();
  await expect(page.getByRole("menuitem", { name: "Open in Catalog" })).toHaveAttribute(
    "href",
    "/w/acme/catalog/main/raw/landing",
  );
  await page.keyboard.press("Escape");
  await page.getByRole("main").getByRole("link", { name: "Files", exact: true }).click();
  await expect(page).toHaveURL(/\/w\/acme\/files\/?$/);
  await expect(places(page).getByRole("link")).toHaveCount(2);
});

test("the person's own files come last as My files, once, and another person's volume keeps its name", async ({
  page,
}) => {
  await open(page, "/w/acme/files", { ...MY_FILES_PAGE, [`GET ${W}/grants`]: ONLY_ME });
  await expect(places(page).getByRole("listitem")).toHaveText([
    /landing\s*In main\.raw/,
    /invoices\s*In main\.sales/,
    /^\s*files\s*In users\.ben\s*$/,
    /^\s*My files\s*Your own volume\s*$/,
  ]);
  await places(page).getByRole("link", { name: "My files" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/files\/users\/asha\/files$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("My files");
  await expect(page.getByText("Only you can see these files")).toBeVisible();
  await expect(page.getByRole("heading", { name: "No files here" })).toBeVisible();
  await expect(tree(page).getByRole("link", { name: "My files" })).toHaveAttribute("aria-current", "page");
});

test("My files that others may see too do not say that only the person can", async ({ page }) => {
  await open(page, "/w/acme/files/users/asha/files", { ...MY_FILES_PAGE, [`GET ${W}/grants`]: { json: GRANTS } });
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("My files");
  await expect(page.getByRole("heading", { name: "No files here" })).toBeVisible();
  await expect(page.getByText("Only you can see these files")).toHaveCount(0);
});

test("the short address of the person's own files opens them, and leads on to the Catalog", async ({ page }) => {
  await open(page, "/w/acme/files/me/files", MY_FILES_PAGE);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("My files");
  await expect(page.getByRole("heading", { name: "No files here" })).toBeVisible();
  await page.getByRole("button", { name: "More actions: My files" }).click();
  await expect(page.getByRole("menuitem", { name: "Open in Catalog" })).toHaveAttribute(
    "href",
    "/w/acme/catalog/users/asha/files",
  );
});

test("My files is there with no other volume, and while the others fail", async ({ page }) => {
  const mine = { [MY_FILES_LOOKUP]: MY_FILES_PAGE[MY_FILES_LOOKUP] ?? [] };
  await open(page, "/w/acme/files", { ...NO_VOLUMES, ...mine });
  await expect(places(page).getByRole("link")).toHaveText([/My files/]);
  await expect(page.getByRole("heading", { name: "No volumes yet" })).toHaveCount(0);
  await page.unrouteAll({ behavior: "wait" });
  await stubApi(page, { ...NO_VOLUMES, ...mine, [`GET ${W}/catalogs`]: refusal(403, "forbidden") });
  await page.reload();
  await expect(page.getByRole("main").getByRole("alert")).toBeVisible();
  await expect(places(page).getByRole("link", { name: "My files" })).toBeVisible();
});

test("a failed read of My files costs none of the others", async ({ page }) => {
  await open(page, "/w/acme/files", { ...FILES_PAGE, [MY_FILES_LOOKUP]: refusal(503, "unavailable") });
  await expect(places(page).getByRole("link")).toHaveText([/landing/, /invoices/]);
  await expect(page.getByRole("main").getByRole("alert")).toHaveCount(0);
});

test("going back from a folder leads to the volume's root", async ({ page }) => {
  await open(page, LANDING);
  await page.getByRole("button", { name: "incoming", exact: true }).click();
  await expect(page).toHaveURL(/\?prefix=incoming%2F$/);
  await expect(page.getByRole("button", { name: "Copy the path of this folder" })).toBeVisible();
  await page.goBack();
  await expect(page).toHaveURL(new RegExp(`${LANDING}$`));
  await expect(files(page)).toContainText("readme.txt");
  await expect(page.getByRole("button", { name: "Copy the path of this folder" })).toHaveCount(0);
});

test("on a phone an open volume does not read the list, and the main button is in the bar at the bottom", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const stubs = await open(page, LANDING);
  await expect(files(page)).toContainText("readme.txt");
  expect(stubs.sent.filter((s) => s.path.endsWith("/objects"))).toEqual([]);
  const upload = await page.getByText("Upload", { exact: true }).boundingBox();
  expect(upload?.y, "Upload is in reach of the thumb").toBeGreaterThan(600);
  await page.getByRole("main").getByRole("link", { name: "Files", exact: true }).click();
  await expect(places(page).getByRole("link")).toHaveCount(2);
  await expect(files(page)).toHaveCount(0);
});

test("who can open a volume is a page of its own, and says so when it is only the person", async ({ page }) => {
  await open(page, LANDING);
  await page.getByRole("button", { name: "More actions: landing" }).click();
  await page.getByRole("menuitem", { name: "Access" }).click();
  await expect(page).toHaveURL(/\?tab=access$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Access");
  await expect(files(page)).toHaveCount(0);
  await page.getByRole("main").getByRole("link", { name: "landing", exact: true }).click();
  await expect(page).toHaveURL(new RegExp(`${LANDING}$`));
  await expect(files(page)).toBeVisible();
});

test("a workspace without volumes says so", async ({ page }) => {
  await open(page, "/w/acme/files", NO_VOLUMES);
  await expect(page.getByRole("heading", { name: "No volumes yet" })).toBeVisible();
  await expect(page.getByRole("button", { name: "New volume" })).toBeVisible();
});

/** A refusal with the server's own words. */
const said = (status: number, code: string, message: string) => ({
  status,
  json: { error: { code, message, support_id: `stub-${status}` } },
});
const CREATE = `POST ${W}/schemas/sch_ops/volumes`;
/** Opens "New volume" and fills it in. */
async function fillVolume(page: Page, name: string) {
  await page.getByRole("button", { name: "New volume" }).click();
  const dialog = page.getByRole("dialog", { name: "New volume" });
  await dialog.getByLabel("Name", { exact: true }).fill(name);
  await dialog.getByLabel("Schema", { exact: true }).selectOption({ label: "main.ops" });
  return dialog;
}

test("New volume creates one in the chosen schema, and opens it", async ({ page }) => {
  const stubs = await open(page, "/w/acme/files", {
    ...FILES_PAGE,
    [CREATE]: {
      status: 201,
      json: { id: "vol_landing", kind: "volume", name: "landing", full_name: "main.raw.landing" },
    },
  });
  const dialog = await fillVolume(page, " landing ");
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(page).toHaveURL(new RegExp(`${LANDING}$`));
  await expect(dialog).toHaveCount(0);
  await expect(files(page)).toContainText("readme.txt");
  const made = stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith("/volumes"));
  expect(made.map((s) => s.request.postDataJSON() as unknown)).toEqual([{ name: "landing" }]);
});

test("New volume says what is missing, and sends nothing", async ({ page }) => {
  const stubs = await open(page, "/w/acme/files", NO_VOLUMES);
  await page.getByRole("button", { name: "New volume" }).click();
  const dialog = page.getByRole("dialog", { name: "New volume" });
  await expect(dialog.getByText("Enter a name.")).toHaveCount(0);
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(dialog.getByText("Enter a name.")).toBeVisible();
  await expect(dialog.getByText("Choose a schema.")).toBeVisible();
  expect(stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith("/volumes"))).toHaveLength(0);
});

test("a name in use is said at the name, until the name is changed", async ({ page }) => {
  const text = "A live volume of the schema has this name.";
  await open(page, "/w/acme/files", { ...FILES_PAGE, [CREATE]: said(409, "conflict", text) });
  const dialog = await fillVolume(page, "landing");
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(dialog.getByText(text)).toBeVisible();
  const name = dialog.getByLabel("Name", { exact: true });
  await expect(name).toHaveAttribute("aria-invalid", "true");
  await name.fill("landing_2");
  await expect(dialog.getByText(text)).toHaveCount(0);
});

for (const [who, status, code, text] of [
  ["a person without the right", 403, "forbidden", "You may not create a volume in this schema."],
  ["a catalog without managed volumes", 400, "invalid_request", "This catalog takes no managed volume."],
] as const)
  test(`${who} reads the refusal in the window, and keeps what was typed`, async ({ page }) => {
    await open(page, "/w/acme/files", { ...FILES_PAGE, [CREATE]: said(status, code, text) });
    const dialog = await fillVolume(page, "raw_files");
    await dialog.getByRole("button", { name: "Create" }).click();
    await expect(dialog.getByRole("alert")).toContainText(text);
    await expect(dialog.getByLabel("Name", { exact: true })).toHaveValue("raw_files");
    await expect(page).toHaveURL(/\/files\/?$/);
  });

test("New volume fits every width", async ({ page }) => {
  await open(page, "/w/acme/files");
  await fitsEverywhere(page, await fillVolume(page, "raw_files"), { modal: true });
});

test("an address that names no volume is not found", async ({ page }) => {
  await open(page, "/w/acme/files/main/raw");
  await expect(page.getByRole("heading", { name: "This volume was not found" })).toBeVisible();
});

test("a volume the server does not show is not found, with the way back to the list", async ({ page }) => {
  await open(page, LANDING, { ...FILES_PAGE, [`GET ${W}/lookup`]: { json: { items: [] } } });
  await expect(page.getByText("This volume was not found")).toBeVisible();
  await page.getByRole("main").getByRole("link", { name: "Files", exact: true }).click();
  await expect(places(page).getByRole("link")).toHaveCount(2);
});

test("a file dropped on the list is uploaded into the open folder", async ({ page }) => {
  const stubs = await open(page, LANDING, {
    ...FILES_PAGE,
    [`POST ${FILES_API}:upload`]: { status: 403, json: {} },
  });
  await page.getByRole("button", { name: "incoming", exact: true }).click();
  await expect(page).toHaveURL(/prefix=/);
  const data = await page.evaluateHandle(() => {
    const d = new DataTransfer();
    d.items.add(new File(["abc"], "abc.txt", { type: "text/plain" }));
    return d;
  });
  const zone = page.getByRole("group", { name: "Files" });
  await zone.dispatchEvent("dragover", { dataTransfer: data });
  await expect(zone).toHaveClass(/f-over/);
  await zone.dispatchEvent("drop", { dataTransfer: data });
  await expect(zone).not.toHaveClass(/f-over/);
  await expect(page.getByRole("list", { name: "Uploads" })).toContainText("abc.txt");
  await expect
    .poll(() => stubs.sent.find((s) => s.path === `${FILES_API}:upload`)?.request.postDataJSON() as unknown)
    .toMatchObject({ path: "incoming/abc.txt", size: 3 });
});

test("a narrowed window never scrolls sideways, even before the page hears of the new width", async ({ page }) => {
  // The browser lays the page out at the new width before it tells scripts about it. Holding that back makes the
  // moment last, so this does not depend on how fast the machine is.
  await page.addInitScript(() => {
    MediaQueryList.prototype.addEventListener = () => {};
  });
  await page.setViewportSize({ width: 1280, height: 800 });
  await open(page, LANDING);
  const left = await tree(page).boundingBox();
  const list = await files(page).boundingBox();
  expect(list?.x, "the files are beside the tree").toBeGreaterThanOrEqual((left?.x ?? 0) + (left?.width ?? 0));
  await page.setViewportSize({ width: 360, height: 780 });
  await expect(page.getByRole("heading", { name: "landing", exact: true })).toBeVisible();
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(360);
});

test("the path of a folder and of a file can be copied for a job or a query", async ({ page, context }) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await open(page, LANDING);
  const copied = () => page.evaluate(() => navigator.clipboard.readText());
  await page.getByRole("button", { name: "More actions: readme.txt" }).click();
  await page.getByRole("menuitem", { name: "Copy path" }).click();
  await expect.poll(copied).toBe("/Volumes/main/raw/landing/readme.txt");
  await page.getByRole("button", { name: "incoming", exact: true }).click();
  await page.getByRole("button", { name: "Copy the path of this folder" }).click();
  await expect(page.getByText("Path copied")).toBeAttached();
  expect(await copied()).toMatch(/^\/Volumes\/main\/raw\/landing\/incoming\/?$/);
});

test("text dragged over the list is left alone", async ({ page }) => {
  await open(page, LANDING);
  const data = await page.evaluateHandle(() => {
    const d = new DataTransfer();
    d.setData("text/plain", "abc");
    return d;
  });
  const zone = page.getByRole("group", { name: "Files" });
  await zone.dispatchEvent("dragover", { dataTransfer: data });
  await expect(zone).not.toHaveClass(/f-over/);
});

test("a volume that keeps no versions asks before a delete here too", async ({ page }) => {
  const object = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/vol_landing" as const;
  const volume = (FILES_PAGE[object] as { json: object }).json;
  const stubs = await open(page, LANDING, {
    ...FILES_PAGE,
    [object]: { json: { ...volume, details: { kind: "managed", versions: false } } },
  });
  await page.getByRole("button", { name: "More actions: readme.txt" }).click();
  await page.getByRole("menuitem", { name: "Delete" }).click();
  await fitsEverywhere(page, page.getByRole("dialog"), { modal: true });
  await expect(page.getByRole("dialog", { name: "Delete readme.txt?" })).toContainText("keeps no versions");
  expect(stubs.sent.filter((s) => s.method === "DELETE")).toEqual([]);
});
