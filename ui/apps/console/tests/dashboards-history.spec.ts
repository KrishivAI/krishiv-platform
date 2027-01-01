// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// DB2-3: a dashboard's History: its versions, what each changed, the comparison with the current one, and a restore,
// also when somebody else saved first.
import { expect, test, type Page } from "@playwright/test";
import { NOT_LOADED, refuseNewChunks } from "./chunks";
import { HISTORY_PAGE, historyPage, SALES, SALES_PAGE, VERSIONS, WS } from "./dashboards-stubs";
import { NOW, stubApi, type Overrides } from "./stubs";

const BASE = `${WS}/dashboards/${SALES}`;

async function open(page: Page, path: string, overrides: Overrides = historyPage()) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  const diffs = () =>
    stubs.sent
      .filter((s) => s.path === `${BASE}/diff`)
      .map((s) => new URL(s.request.url()).searchParams)
      .map((q) => `${q.get("from")}-${q.get("to")}`);
  return { stubs, diffs };
}
const panel = (page: Page) => page.getByRole("region", { name: "History", exact: true });
const versions = (page: Page) =>
  panel(page).getByRole("list", { name: "Versions, newest first" }).locator("button[aria-expanded]");

test("the button opens the panel, the address keeps it, and closing gives the button the focus back", async ({
  page,
}) => {
  const { stubs } = await open(page, SALES_PAGE);
  const button = page.getByRole("button", { name: "More actions: Sales" });
  expect(stubs.sent.some((s) => s.path === `${BASE}/versions`)).toBe(false);
  await button.click();
  await page.getByRole("menuitem", { name: "History" }).click();
  await expect(panel(page)).toBeVisible();
  await expect(page).toHaveURL(HISTORY_PAGE);
  await expect(versions(page)).toHaveCount(5);
  await panel(page).getByRole("button", { name: "Close history" }).click();
  await expect(panel(page)).toHaveCount(0);
  await expect(button).toBeFocused();
  await expect(page).toHaveURL(SALES_PAGE);
});

test("the panel's code does not load: the dashboard stays, and a reload opens the panel", async ({ page }) => {
  const chunks = await refuseNewChunks(page);
  await open(page, SALES_PAGE);
  await expect(page.getByRole("heading", { level: 1, name: "Sales" })).toBeVisible();
  const tile = page.getByRole("region", { name: "Orders by day", exact: true });
  await expect(tile).toBeVisible();
  // The panels' own code has come before anything is refused.
  await expect(page.locator("[aria-busy=true]")).toHaveCount(0);
  chunks.failing = true;
  await page.getByRole("button", { name: "More actions: Sales" }).click();
  await page.getByRole("menuitem", { name: "History" }).click();
  await expect(page.getByRole("heading", NOT_LOADED)).toBeInViewport();
  expect(chunks.refused).toBeGreaterThan(0);
  await expect(tile).toBeVisible();
  await expect(page).toHaveURL(HISTORY_PAGE);
  chunks.failing = false;
  await page.getByRole("button", { name: "Reload", exact: true }).click();
  await expect(versions(page)).toHaveCount(5);
  await expect(page.getByRole("heading", NOT_LOADED)).toHaveCount(0);
});

test("the newest version shows what the last save changed, in the dashboard's words", async ({ page }) => {
  const { diffs } = await open(page, HISTORY_PAGE);
  // Nothing is compared before a version is opened.
  await expect(versions(page)).toHaveCount(5);
  expect(diffs()).toEqual([]);
  await versions(page).first().click();
  await expect(versions(page).first()).toHaveAttribute("aria-expanded", "true");
  await expect(page).toHaveURL(`${HISTORY_PAGE}&version=5`);
  await expect(versions(page).first()).toContainText(/Current\s*by you/);
  await expect(versions(page).nth(2)).toContainText("Before the new regions");
  await expect(panel(page).getByRole("heading", { level: 3 })).toHaveText([
    /^time_range\s*Changed$/,
    /^Chart “Orders by day”: source\.sql\s*Changed$/,
    /^Chart “Margin”\s*Added$/,
    /^Filter “country”\s*Removed$/,
    /^Charts\s*New order$/,
  ]);
  const sql = panel(page).getByRole("region", { name: "Change of Chart “Orders by day”: source.sql" });
  await expect(sql.locator(".gap")).toHaveCount(1);
  await expect(sql.locator(".del")).toHaveText("WHERE placed_at > current_date - 1");
  await expect(sql.locator(".add")).toHaveCount(2);
  expect(diffs()).toEqual(["4-5"]);
  // The current version has nothing to restore.
  await expect(panel(page).getByRole("button", { name: "Restore this version" })).toHaveCount(0);
});

test("an older version is compared with the one before it or with the current one", async ({ page }) => {
  const { diffs } = await open(page, HISTORY_PAGE);
  await versions(page).nth(2).click();
  await expect.poll(diffs).toEqual(["2-3"]);
  await panel(page).getByRole("button", { name: "With the current one" }).click();
  await expect.poll(diffs).toEqual(["2-3", "3-5"]);
  await versions(page).last().click();
  await expect.poll(diffs).toEqual(["2-3", "3-5", "1-5"]);
  await panel(page).getByRole("button", { name: "With the one before" }).click();
  await expect(panel(page).getByText("This is the first version")).toBeVisible();
  // One row is open at a time, and a second press closes it.
  await expect(panel(page).locator('button[aria-expanded="true"]')).toHaveCount(1);
  await versions(page).last().click();
  await expect(panel(page).locator('button[aria-expanded="true"]')).toHaveCount(0);
  await expect(page).toHaveURL(HISTORY_PAGE);
});

test("the address opens a version, and another filter keeps it open", async ({ page }) => {
  const { diffs } = await open(page, `${HISTORY_PAGE}&version=3`);
  await expect(versions(page).nth(2)).toHaveAttribute("aria-expanded", "true");
  await expect.poll(diffs).toEqual(["2-3"]);
  await page.getByRole("combobox", { name: "Period" }).selectOption({ label: "Last 24 h" });
  await expect(page).toHaveURL(`${SALES_PAGE}?range=last_24h&history=1&version=3`);
  await expect(versions(page).nth(2)).toHaveAttribute("aria-expanded", "true");
});

test("a reader compares versions, each with the name of who saved it, and is offered no restore", async ({ page }) => {
  const overrides = historyPage();
  const one = `GET ${BASE}`;
  overrides[one] = { json: { ...(overrides[one] as { json: object }).json, privileges: ["READ"] } };
  await open(page, HISTORY_PAGE, overrides);
  await expect(versions(page).nth(1)).toContainText("Meera Shah");
  await expect(versions(page).nth(3)).toContainText("deploy-bot");
  await versions(page).nth(2).click();
  await expect(panel(page).getByRole("button", { name: "With the current one" })).toBeVisible();
  await expect(panel(page).getByRole("button", { name: "Restore" })).toHaveCount(0);
});

test("another filter keeps the panel open", async ({ page }) => {
  await open(page, HISTORY_PAGE);
  await expect(versions(page)).toHaveCount(5);
  await page.getByRole("combobox", { name: "Period" }).selectOption({ label: "Last 24 h" });
  await expect(page).toHaveURL(`${SALES_PAGE}?range=last_24h&history=1`);
  await expect(versions(page)).toHaveCount(5);
});

test("a restore names the version and the object's own, then shows the new current one", async ({ page }) => {
  const { stubs } = await open(page, HISTORY_PAGE);
  await versions(page).nth(2).click();
  const restored = [historyPage({ title: "Sales, restored" })[`GET ${BASE}`]].flat()[0]?.json as object;
  await page.route(`**${BASE}:restore`, async (route) => {
    const body = { ...restored, version: 4 };
    await page.route(`**${BASE}`, (r) => r.fulfill({ json: body }));
    await page.route(`**${BASE}/versions?*`, (r) =>
      r.fulfill({ json: { items: [{ ...VERSIONS[0], id: "ver_6", number: 6 }, ...VERSIONS] } }),
    );
    const request = route.request();
    expect(request.postDataJSON()).toEqual({ number: 3 });
    expect(request.headers()["if-match"]).toBe('"3"');
    expect(request.headers()["idempotency-key"]).toMatch(/^[0-9a-f-]{36}$/);
    await route.fulfill({ json: body });
  });
  await panel(page).getByRole("button", { name: "Restore this version" }).click();
  await expect(page.getByRole("heading", { level: 1, name: "Sales, restored" })).toBeVisible();
  await expect(panel(page).getByRole("status").first()).toContainText("is the current one again");
  await expect(versions(page)).toHaveCount(6);
  await expect(panel(page).locator('button[aria-expanded="true"]')).toHaveCount(0);
  await expect(panel(page).getByRole("status").first()).toBeFocused();
  // The panels ran again for the new version.
  expect(stubs.sent.filter((s) => s.path === `${BASE}:run`).length).toBeGreaterThan(1);
});

test("a save by somebody else stops the restore and is said", async ({ page }) => {
  const { stubs } = await open(page, HISTORY_PAGE, {
    ...historyPage(),
    [`POST ${BASE}:restore`]: {
      status: 412,
      json: { error: { class: "stale_version", message: "The object has another version." } },
    },
  });
  await versions(page).nth(1).click();
  const reads = () => stubs.sent.filter((s) => s.path === BASE).length;
  const before = reads();
  await panel(page).getByRole("button", { name: "Restore this version" }).click();
  await expect(panel(page).getByRole("alert")).toContainText("Somebody saved in the meantime");
  // The page says it first and then reads the dashboard again.
  await expect.poll(reads).toBeGreaterThan(before);
  await expect(panel(page).getByRole("button", { name: "Restore this version" })).toBeEnabled();
});

test("older versions are read on demand", async ({ page }) => {
  await open(page, HISTORY_PAGE, {
    ...historyPage(),
    [`GET ${BASE}/versions`]: { json: { items: VERSIONS.slice(0, 2), next_page_token: "t2" } },
  });
  await page.route(`**${BASE}/versions?*page_token=t2*`, (r) => r.fulfill({ json: { items: VERSIONS.slice(2) } }));
  await panel(page).getByRole("button", { name: "Show older versions" }).click();
  await expect(versions(page)).toHaveCount(5);
  await expect(panel(page).getByRole("button", { name: "Show older versions" })).toHaveCount(0);
});

test("on a phone, picking a version brings its changes into view", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 600 });
  await open(page, HISTORY_PAGE);
  await versions(page).nth(1).click();
  await expect(panel(page).getByRole("button", { name: "Restore this version" })).toBeInViewport();
});

test("a history that cannot be read leaves the dashboard readable", async ({ page }) => {
  await open(page, HISTORY_PAGE, {
    ...historyPage(),
    [`GET ${BASE}/versions`]: { status: 403, json: { error: { class: "forbidden", message: "No." } } },
  });
  await expect(panel(page).getByText("The history could not be read")).toBeVisible();
  await expect(page.getByRole("region", { name: "Orders", exact: true })).toBeVisible();
});
