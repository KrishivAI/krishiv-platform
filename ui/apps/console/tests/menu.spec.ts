// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The side menu in its groups and "+ New": what each shows for a full report, the waiting requests on Access, the pages
// behind Activity, New by keyboard, and both at every screen size, light and dark.
import { expect, test, type Page } from "@playwright/test";
import { TABLE_LOADS_SERVED } from "../src/lib/catalog/served";
import { CAPABILITIES, runningClock, stubApi } from "./stubs";
import { fitsEverywhere } from "./widths";

const CREATE = ["CREATE"];
const FULL = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
    json: {
      ...CAPABILITIES,
      verbs: { table: CREATE, connection: CREATE, dashboard: CREATE, alert: CREATE, compute: CREATE },
      pages: [...CAPABILITIES.pages, "dashboards", "alerts", "monitoring", "approvals", "usage", "audit"],
    },
  },
};
async function open(page: Page, path = "/w/acme") {
  await runningClock(page);
  const stubs = await stubApi(page, FULL);
  await page.goto(path);
  await stubs.settled();
}
const menu = (page: Page) => page.getByRole("navigation", { name: "Workspace" });
const plus = (page: Page) => page.getByRole("button", { name: "New", exact: true });

test("the menu holds its groups, and says how many requests wait", async ({ page }) => {
  await open(page);
  await expect(menu(page).getByRole("link")).toHaveText([
    "Home",
    "Catalog",
    "SQL",
    "Dashboards",
    "Files",
    "Activity",
    "Computes",
    "Access 2",
    "Usage",
    "Audit",
    "Settings",
  ]);
  await expect(menu(page).getByRole("link", { name: "Access, 2 requests waiting" })).toBeVisible();
});

test("Activity opens its first page, and the entry stays marked on each of its tabs", async ({ page }) => {
  await open(page);
  await menu(page).getByRole("link", { name: "Activity" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/queries$/);
  const tabs = page.getByRole("navigation", { name: "Activity" });
  await expect(tabs.getByRole("link")).toHaveText(["Queries", "Alerts", "Health"]);
  for (const [name, path] of [
    ["Alerts", "alerts"],
    ["Health", "monitoring"],
  ] as const) {
    await tabs.getByRole("link", { name }).click();
    await expect(page).toHaveURL(new RegExp(`/w/acme/${path}$`));
    await expect(tabs.getByRole("link", { name })).toHaveAttribute("aria-current", "page");
    await expect(menu(page).getByRole("link", { name: "Activity" })).toHaveAttribute("aria-current", "page");
  }
});

test("n opens New; the arrows walk it, Escape gives the focus back, Enter opens the page", async ({ page }) => {
  await open(page);
  const items = page.getByRole("menuitem");
  await page.keyboard.press("n");
  await expect(items).toHaveText([
    "Query",
    "Dashboard",
    ...(TABLE_LOADS_SERVED ? ["Load data"] : []),
    "Connection",
    "Alert",
    "Compute",
  ]);
  await expect(items.first()).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(items).toHaveCount(0);
  await expect(plus(page)).toBeFocused();
  await page.keyboard.press("n");
  await page.keyboard.press("ArrowUp");
  await expect(page.getByRole("menuitem", { name: "Compute" })).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/\/w\/acme\/computes\/new$/);
});

test("n is a letter while a person types", async ({ page }) => {
  await open(page, "/w/acme/access");
  const find = page.getByRole("searchbox", { name: "Find by name or address" });
  await find.press("n");
  await expect(find).toHaveValue("n");
  await expect(page.getByRole("menuitem")).toHaveCount(0);
});

test("New dashboard opens the form, once", async ({ page }) => {
  await open(page);
  await plus(page).click();
  await page.getByRole("menuitem", { name: "Dashboard" }).click();
  await expect(page.getByRole("dialog")).toBeVisible();
  await expect(page).toHaveURL(/\/w\/acme\/dashboards$/);
});

test("New fits every screen, light and dark", async ({ page }) => {
  test.setTimeout(120_000);
  await open(page);
  await plus(page).click();
  await fitsEverywhere(page, page.getByRole("menu"));
});

test("the menu fits every screen that keeps it open, light and dark", async ({ page }) => {
  test.setTimeout(120_000);
  await open(page);
  await fitsEverywhere(page, menu(page), { from: 768 });
});
