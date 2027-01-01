// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The menu and what a person makes from anywhere: the entries of a full report, the requests that wait, the pages
// behind Data and Activity, the palette's "New ..." commands, the list of keys, and the menu at every screen size, light and dark.
import { expect, test, type Page } from "@playwright/test";
import { CAPABILITIES, EXTERNAL, lookedUp, type Overrides, runningClock, stubApi } from "./stubs";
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
/** Runs a command of the palette, by its whole name. */
async function run(page: Page, command: string) {
  await page.keyboard.press("Control+k");
  const palette = page.getByRole("dialog", { name: "Search and commands" });
  await palette.getByRole("combobox").fill(command);
  await palette.getByRole("option", { name: command }).click();
}
/** The new query holds the table. The page drops `?from=` from its address once it has read it, so the address with it
 * is there for a moment only and no test may wait for it. */
async function startsFromOrder(page: Page) {
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toContainText("FROM main.sales.`order`");
  await expect(page).toHaveURL(/\/w\/acme\/sql\/?$/);
}

test("the menu holds its entries, and says how many requests wait", async ({ page }) => {
  await open(page);
  await expect(menu(page).getByRole("link")).toHaveText([
    "Home",
    "Data",
    "SQL",
    "Jobs",
    "Dashboards",
    "Activity 2",
    "Settings",
  ]);
  await expect(menu(page).getByRole("link", { name: "Activity, 2 requests waiting" })).toBeVisible();
});

test("Activity opens with all of it, and the entry stays marked on each of its pages", async ({ page }) => {
  await open(page);
  await menu(page).getByRole("link", { name: "Activity" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/activity$/);
  const tabs = page.getByRole("navigation", { name: "Activity" });
  await expect(tabs.getByRole("link")).toHaveText(["All", "Queries", "Runs", "Alerts", "Requests"]);
  for (const [name, path] of [
    ["Queries", "queries"],
    ["Alerts", "alerts"],
  ] as const) {
    await tabs.getByRole("link", { name }).click();
    await expect(page).toHaveURL(new RegExp(`/w/acme/${path}$`));
    await expect(tabs.getByRole("link", { name })).toHaveAttribute("aria-current", "page");
    await expect(menu(page).getByRole("link", { name: "Activity" })).toHaveAttribute("aria-current", "page");
  }
});

test("Data has the catalog and the files as tabs, and stays marked on both", async ({ page }) => {
  await open(page);
  await menu(page).getByRole("link", { name: "Data" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/catalog$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Data");
  const tabs = page.getByRole("navigation", { name: "Data", exact: true });
  await expect(tabs.getByRole("link")).toHaveText(["Tables", "Files"]);
  for (const [name, path] of [
    ["Files", "files"],
    ["Tables", "catalog"],
  ] as const) {
    await tabs.getByRole("link", { name }).click();
    await expect(page).toHaveURL(new RegExp(`/w/acme/${path}/?$`));
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Data");
    await expect(tabs.getByRole("link", { name })).toHaveAttribute("aria-current", "page");
    await expect(menu(page).getByRole("link", { name: "Data" })).toHaveAttribute("aria-current", "page");
  }
});

test("a person who may open only the files sees them under their own name, without tabs", async ({ page }) => {
  await open(page, "/w/acme/files", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
      json: { ...CAPABILITIES, pages: ["home", "files"] },
    },
  });
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Files");
  await expect(page.getByRole("navigation", { name: "Data", exact: true })).toHaveCount(0);
});

test("the palette has a command for each thing the person may make, but a compute", async ({ page }) => {
  await open(page);
  await page.keyboard.press("Control+k");
  const palette = page.getByRole("dialog", { name: "Search and commands" });
  await palette.getByRole("combobox").fill("new ");
  await expect(palette.getByRole("option")).toHaveText(["New query", "New dashboard", "New connection", "New alert"]);
});

test("New query on a table names it and starts from it", async ({ page }) => {
  await open(page, "/w/acme/catalog/main/sales/order", ORDER);
  await expect(page.getByRole("heading", { level: 1 })).toContainText("order");
  await page.keyboard.press("Control+k");
  const palette = page.getByRole("dialog", { name: "Search and commands" });
  await palette.getByRole("combobox").fill("new query");
  const command = palette.getByRole("option", { name: "New query" });
  await expect(command).toContainText("Starts from main.sales.order");
  await command.click();
  await startsFromOrder(page);
});

test("Cancel on a page a command opened leads back to where the person was", async ({ page }) => {
  await open(page, "/w/acme/catalog/main/sales", EXTERNAL);
  await run(page, "New alert");
  await expect(page).toHaveURL(/\/alerts\/new$/);
  await page.getByRole("link", { name: "Cancel" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/catalog\/main\/sales$/);
  // Opened by its address there is no page to go back to: the connection.
  await page.goto("/w/acme/catalog/__connections/con_crm/edit");
  await page.getByRole("link", { name: "Cancel" }).click();
  await expect(page).toHaveURL(/\/__connections\/con_crm$/);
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
    "Move in a menu or a list",
    "Open the marked entry",
    "Close a menu or a dialog",
    "Show this list",
  ]);
  // An arrow is read as a word.
  await expect(keys.getByRole("definition").nth(1)).toMatchAriaSnapshot(`- definition: Up arrow or Down arrow`);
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
  await page.keyboard.press("Escape");
  await expect(keys).toHaveCount(0);
  // The same list for a person without a keyboard's "?": a command.
  await run(page, "Keyboard shortcuts");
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
  await run(page, "New dashboard");
  await expect(page.getByRole("dialog", { name: "New dashboard" })).toBeVisible();
  await expect(page).toHaveURL(/\/w\/acme\/dashboards$/);
});

test("the menu fits every screen, light and dark", async ({ page }) => {
  test.setTimeout(120_000);
  await open(page);
  await fitsEverywhere(page, menu(page));
});
