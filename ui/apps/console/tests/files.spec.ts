// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Files page: the volumes a person may read, the files of the open one, and files dropped onto them.
import { expect, test, type Page } from "@playwright/test";
import { FILES_PAGE, MY_FILES_LOOKUP, MY_FILES_PAGE, NO_VOLUMES, NOW, refusal, stubApi, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const LANDING = "/w/acme/files/main/raw/landing";
const FILES_API = `${W}/volumes/vol_landing/files`;

async function open(page: Page, path: string, overrides: Overrides = FILES_PAGE) {
  const url = test.info().project.use.baseURL ?? "http://127.0.0.1:4173";
  await page.context().addCookies([{ name: "krishiv_session", value: "s1", url }]);
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}
const places = (page: Page) => page.getByRole("navigation", { name: "Volumes" });

test("lists the volumes of every schema, and opens one beside them", async ({ page }) => {
  const stubs = await open(page, "/w/acme/files");
  await expect(places(page).getByRole("link")).toHaveText([/landing\s*main\.raw/, /invoices\s*main\.sales/]);
  const asked = stubs.sent.filter((s) => s.path.endsWith("/objects")).map((s) => new URL(s.request.url()));
  expect(asked.map((u) => u.searchParams.get("kind"))).toEqual(["volume", "volume"]);
  await expect(page.getByRole("heading", { name: "Choose a volume" })).toBeVisible();
  await places(page)
    .getByRole("link", { name: /landing/ })
    .click();
  await expect(page).toHaveURL(new RegExp(`${LANDING}$`));
  await expect(page.getByRole("heading", { name: "main.raw.landing" })).toBeVisible();
  await expect(places(page).locator("[aria-current=page]")).toContainText("landing");
  await expect(page.getByRole("table", { name: "Files" })).toContainText("readme.txt");
  await expect(page.getByRole("link", { name: "Open in Catalog" })).toHaveAttribute(
    "href",
    "/w/acme/catalog/main/raw/landing",
  );
});

test("the person's own volume comes first as My files, once, and another person's keeps its name", async ({ page }) => {
  await open(page, "/w/acme/files", MY_FILES_PAGE);
  await expect(places(page).getByRole("link")).toHaveText([
    /^\s*My files\s*users\.asha\.files\s*$/,
    /landing\s*main\.raw/,
    /invoices\s*main\.sales/,
    /^\s*files\s*users\.ben\s*$/,
  ]);
  await places(page)
    .getByRole("link", { name: /My files/ })
    .click();
  await expect(page).toHaveURL(/\/w\/acme\/files\/users\/asha\/files$/);
  await expect(places(page).locator("[aria-current=page]")).toContainText("My files");
  await expect(page.getByText("Your own files live here.")).toBeVisible();
});

test("My files is there in a workspace with no other volume, and while the others fail", async ({ page }) => {
  const mine = { [MY_FILES_LOOKUP]: MY_FILES_PAGE[MY_FILES_LOOKUP] ?? [] };
  await open(page, "/w/acme/files", { ...NO_VOLUMES, ...mine });
  await expect(places(page).getByRole("link")).toHaveText([/My files/]);
  await expect(page.getByRole("heading", { name: "No volumes yet" })).toHaveCount(0);
  await page.unrouteAll({ behavior: "wait" });
  await stubApi(page, { ...NO_VOLUMES, ...mine, [`GET ${W}/catalogs`]: refusal(403, "forbidden") });
  await page.reload();
  await expect(places(page).getByRole("alert")).toBeVisible();
  await expect(places(page).getByRole("link", { name: /My files/ })).toBeVisible();
});

test("a failed read of My files costs none of the others", async ({ page }) => {
  await open(page, "/w/acme/files", { ...FILES_PAGE, [MY_FILES_LOOKUP]: refusal(503, "unavailable") });
  await expect(places(page).getByRole("link")).toHaveText([/landing/, /invoices/]);
  await expect(places(page).getByRole("alert")).toHaveCount(0);
});

test("on a phone My files opens from the list, and says it is the person's own", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page, "/w/acme/files", MY_FILES_PAGE);
  await places(page)
    .getByRole("link", { name: /My files/ })
    .click();
  await expect(page.getByText("Your own files live here.")).toBeVisible();
  await expect(places(page)).toHaveCount(0);
});

test("the open volume's own entry leads back to its root", async ({ page }) => {
  await open(page, LANDING);
  await page.getByRole("button", { name: "incoming/" }).click();
  await expect(page).toHaveURL(/\?prefix=incoming%2F$/);
  await places(page)
    .getByRole("link", { name: /landing/ })
    .click();
  await expect(page).toHaveURL(new RegExp(`${LANDING}$`));
  await expect(page.getByText("Uploads go to incoming/")).toHaveCount(0);
});

test("on a phone each address shows one part, and an open volume does not read the list", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const stubs = await open(page, LANDING);
  await expect(page.getByRole("table", { name: "Files" })).toContainText("readme.txt");
  await expect(places(page)).toHaveCount(0);
  expect(stubs.sent.filter((s) => s.path.endsWith("/objects"))).toEqual([]);
  await page.getByRole("link", { name: "All volumes" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/files\/?$/);
  await expect(places(page).getByRole("link")).toHaveCount(2);
  await expect(page.getByRole("table", { name: "Files" })).toHaveCount(0);
});

test("a workspace without volumes says so", async ({ page }) => {
  await open(page, "/w/acme/files", NO_VOLUMES);
  await expect(page.getByRole("heading", { name: "No volumes yet" })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Choose a volume" })).toHaveCount(0);
});

test("an address that names no volume is not found", async ({ page }) => {
  await open(page, "/w/acme/files/main/raw");
  await expect(page.getByRole("heading", { name: "This volume was not found" })).toBeVisible();
});

test("a volume the server does not show is not found, with the list still there", async ({ page }) => {
  await open(page, LANDING, { ...FILES_PAGE, [`GET ${W}/lookup`]: { json: { items: [] } } });
  await expect(page.getByText("This volume was not found")).toBeVisible();
  await expect(places(page).getByRole("link")).toHaveCount(2);
});

test("a file dropped on the list is uploaded into the open folder", async ({ page }) => {
  const stubs = await open(page, LANDING, {
    ...FILES_PAGE,
    [`POST ${FILES_API}:upload`]: { status: 403, json: {} },
  });
  await page.getByRole("button", { name: "incoming/" }).click();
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
  await expect(page.getByRole("list", { name: "Uploads" })).toContainText("incoming/abc.txt");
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
  const list = await places(page).boundingBox();
  const files = await page.getByRole("region", { name: "main.raw.landing" }).boundingBox();
  expect(files?.x, "the files are beside the volumes").toBeGreaterThanOrEqual((list?.x ?? 0) + (list?.width ?? 0));
  await page.setViewportSize({ width: 360, height: 780 });
  await expect(page.getByRole("heading", { name: "main.raw.landing" })).toBeVisible();
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(360);
});

test("the path of a folder and of a file can be copied for a job or a query", async ({ page, context }) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await open(page, LANDING);
  const copied = () => page.evaluate(() => navigator.clipboard.readText());
  await page.getByRole("button", { name: "Copy the path of this folder" }).click();
  await expect(page.getByText("Path copied")).toBeAttached();
  expect(await copied()).toBe("/Volumes/main/raw/landing");
  await page.getByRole("button", { name: "More actions: readme.txt" }).click();
  await page.getByRole("menuitem", { name: "Copy path" }).click();
  await expect.poll(copied).toBe("/Volumes/main/raw/landing/readme.txt");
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
