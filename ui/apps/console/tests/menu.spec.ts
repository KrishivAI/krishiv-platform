// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The side menu in its groups and "+ New": what each shows for a full report, the waiting requests on Access, the pages
// behind Activity, New by keyboard, and both at every screen size, light and dark.
import { expect, test, type Page } from "@playwright/test";
import { TABLE_LOADS_SERVED } from "../src/lib/catalog/served";
import { CAPABILITIES, lookedUp, type Overrides, runningClock, stubApi } from "./stubs";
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
async function open(page: Page, path = "/w/acme", more: Overrides = {}) {
  await runningClock(page);
  const stubs = await stubApi(page, { ...FULL, ...more });
  await page.goto(path);
  await stubs.settled();
}
const ORDER = lookedUp("tbl_order", "table", "main.sales.order");
const menu = (page: Page) => page.getByRole("navigation", { name: "Workspace" });
const plus = (page: Page) => page.getByRole("button", { name: "New", exact: true });
/** The new query holds the table. The page drops `?from=` from its address once it has read it, so the address with it
 * is there for a moment only and no test may wait for it. */
async function startsFromOrder(page: Page) {
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toContainText("FROM main.sales.`order`");
  await expect(page).toHaveURL(/\/w\/acme\/sql\/?$/);
}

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

test("New on a table names it, and a query starts from it", async ({ page }) => {
  await open(page, "/w/acme/catalog/main/sales/order", ORDER);
  await expect(page.getByRole("heading", { level: 1 })).toContainText("order");
  await page.keyboard.press("n");
  await expect(page.getByRole("menu")).toContainText("Starts from main.sales.order");
  await page.getByRole("menuitem", { name: "Query" }).click();
  await startsFromOrder(page);
});

test("the palette has New's entries by the words a person would type, from the open table", async ({ page }) => {
  await open(page, "/w/acme/catalog/main/sales/order", ORDER);
  await expect(page.getByRole("heading", { level: 1 })).toContainText("order");
  await page.keyboard.press("Control+k");
  const palette = page.getByRole("dialog", { name: "Search and commands" });
  await palette.getByRole("combobox").fill("new query");
  await palette.getByRole("option", { name: "New query" }).click();
  await startsFromOrder(page);
});

test("Cancel on a page New opened leads back to where the person was", async ({ page }) => {
  await open(page, "/w/acme/catalog/main/sales");
  await plus(page).click();
  await page.getByRole("menuitem", { name: "Alert" }).click();
  await expect(page).toHaveURL(/\/alerts\/new$/);
  await page.getByRole("link", { name: "Cancel" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/catalog\/main\/sales$/);
  // Opened by its address there is no page to go back to: the list.
  await page.goto("/w/acme/computes/new");
  await page.getByRole("link", { name: "Cancel" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/computes$/);
});

test("? lists the keys, and is a character while a person types", async ({ page }) => {
  await open(page, "/w/acme/access");
  const keys = page.getByRole("dialog", { name: "Keyboard shortcuts" });
  const find = page.getByRole("searchbox", { name: "Find by name or address" });
  await find.press("?");
  await expect(find).toHaveValue("?");
  await expect(keys).toHaveCount(0);
  await find.blur();
  await page.keyboard.press("?");
  await expect(keys).toBeVisible();
  await expect(keys.getByRole("term")).toHaveText([
    "Search, go to a page or run a command",
    "Open New",
    "Move in a menu or a list",
    "Open the marked entry",
    "Close a menu or a dialog",
    "Show this list",
  ]);
  // An arrow is read as a word.
  await expect(keys.getByRole("definition").nth(2)).toMatchAriaSnapshot(`- definition: Up arrow or Down arrow`);
  // A key is on the row of its action.
  const middles = (role: "term" | "definition") =>
    keys.getByRole(role).evaluateAll((all) =>
      all.map((e) => {
        const box = e.getBoundingClientRect();
        return box.top + box.height / 2;
      }),
    );
  const actions = await middles("term");
  for (const [i, y] of (await middles("definition")).entries()) expect(Math.abs(y - (actions[i] ?? 0))).toBeLessThan(3);
  // The dialog has the keys now.
  await page.keyboard.press("n");
  await expect(page.getByRole("menuitem")).toHaveCount(0);
  await page.keyboard.press("Escape");
  await expect(keys).toHaveCount(0);
  // The page has a closed help text beside its title: "n" works there too.
  await page.keyboard.press("n");
  await expect(page.getByRole("menu", { name: "New" })).toBeVisible();
  await page.keyboard.press("Escape");
  // The same list for a person without a keyboard's "?": a command.
  await page.keyboard.press("Control+k");
  const palette = page.getByRole("dialog", { name: "Search and commands" });
  await palette.getByRole("combobox").fill("shortcuts");
  await palette.getByRole("option", { name: "Keyboard shortcuts" }).click();
  await expect(keys).toBeVisible();
});

test("the list of keys fits every screen, light and dark", async ({ page }) => {
  test.setTimeout(120_000);
  await open(page);
  await page.keyboard.press("?");
  await fitsEverywhere(page, page.getByRole("dialog", { name: "Keyboard shortcuts" }), { modal: true });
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
