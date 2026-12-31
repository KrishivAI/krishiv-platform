// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The catalog tree of the SQL page.
import { expect, test } from "@playwright/test";
import { OBJECT_ORDER, SCHEMAS } from "./stubs";
import { fitsEverywhere } from "./widths";
import { type Json, WS, open, typeSql } from "./sql-page";

test("a failed catalog read shows its text, Try again and the whole support id", async ({ page }) => {
  test.setTimeout(90_000);
  const id = "4bf92f3577b34da6a3ce929d0e0e4736";
  await open(
    page,
    {},
    {
      [`GET ${WS}/catalogs`]: {
        status: 503,
        json: { error: { code: "KRISHIV_UNAVAILABLE", message: "The catalog is not available.", support_id: id } },
      },
    },
  );
  // A tree without rows is announced as a group, never as an empty tree.
  await expect(page.getByRole("tree")).toHaveCount(0);
  const row = page.locator(".k-tree-note.err");
  await expect(row).toContainText("This list did not load.");
  await expect(row.getByRole("button").first()).toHaveText("Try again");
  const text = row.getByText(id);
  await expect(text).toBeVisible();
  await fitsEverywhere(page, row, { from: 1024 });
  await page.setViewportSize({ width: 1440, height: 900 });
  const pane = await row.boundingBox();
  const retry = await row.getByRole("button").first().boundingBox();
  const code = await text.boundingBox();
  if (!pane || !retry || !code) throw new Error("the row is not on the page");
  expect(code.y).toBeGreaterThanOrEqual(retry.y + retry.height);
  expect(code.x + code.width).toBeLessThanOrEqual(pane.x + pane.width);
});

test("without a catalog the tree says who to ask", async ({ page }) => {
  await open(page, {}, { [`GET ${WS}/catalogs`]: { json: { items: [] } } });
  const note = page.locator(".k-tree-note");
  await expect(note).toHaveText("No catalogs are shared with you. Ask your admin for access.");
  await fitsEverywhere(page, note, { from: 1024 });
});

test("on a phone the tables are a drawer: it opens from its button, and Insert closes it", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page);
  const button = page.getByRole("button", { name: "Tables", exact: true });
  const drawer = page.getByRole("dialog", { name: "Tables" });
  // It never opens by itself.
  await expect(button).toBeVisible();
  await expect(drawer).toHaveCount(0);
  await expect(page.getByRole("tree")).toHaveCount(0);

  await button.click();
  await expect(drawer.getByRole("tree")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(drawer).toHaveCount(0);
  await expect(button).toBeFocused();

  await typeSql(page, "SELECT * FROM ");
  await button.click();
  const row = (name: string) => drawer.locator(".k-tree-item").filter({ has: page.getByText(name, { exact: true }) });
  await row("main").click();
  await drawer.getByRole("button", { name: "Insert main" }).click();
  await expect(drawer).toHaveCount(0);
  const editor = page.getByRole("textbox", { name: "SQL statement" });
  await expect(editor).toContainText("SELECT * FROM main");
  await expect(editor).toBeFocused();

  // A window made wide again shows the side in its place, once its button opens it.
  await button.click();
  await expect(drawer).toBeVisible();
  await page.setViewportSize({ width: 1440, height: 900 });
  await expect(drawer).toHaveCount(0);
  await page.getByRole("button", { name: "Left section" }).click();
  await expect(page.getByRole("complementary", { name: "Tables" })).toBeVisible();
});

test("Share the query says what the other person gets, then copies the text", async ({ page }) => {
  test.setTimeout(90_000);
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  await open(page);
  await typeSql(page, "SELECT 42 AS answer");
  await page.getByRole("button", { name: "More actions: New query" }).click();
  // A new query has no file a job could take.
  await expect(page.getByRole("menuitem", { name: "Schedule" })).toHaveCount(0);
  await page.getByRole("menuitem", { name: "Share the query" }).click();
  const dialog = page.getByRole("dialog", { name: "Share the query" });
  await expect(dialog).toContainText("not your result. They run it with their own access");
  await expect(dialog.getByRole("textbox", { name: "The query they get" })).toHaveValue("SELECT 42 AS answer");
  await fitsEverywhere(page, dialog, { modal: true });
  await dialog.getByRole("button", { name: "Copy the query" }).click();
  await expect(dialog.getByRole("status")).toHaveText("Copied. Paste it in a message.");
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe("SELECT 42 AS answer");
});

test("a browser that refuses to copy says so and leaves the text to copy by hand", async ({ page }) => {
  await page.addInitScript(() =>
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText: () => Promise.reject(new Error("refused")) },
    }),
  );
  await open(page);
  await page.getByRole("button", { name: "More actions: New query" }).click();
  await page.getByRole("menuitem", { name: "Share the query" }).click();
  const dialog = page.getByRole("dialog", { name: "Share the query" });
  await dialog.getByRole("button", { name: "Copy the query" }).click();
  await expect(dialog.getByRole("status")).toHaveText("Copying did not work. Select the text above and copy it.");
  await expect(dialog.getByRole("textbox", { name: "The query they get" })).toBeVisible();
});

test("the tree names kinds in words, explains a masked column, and Insert puts a name in the query", async ({
  page,
}) => {
  test.setTimeout(90_000);
  await open(
    page,
    {},
    {
      [`GET ${WS}/schemas/sch_sales/objects`]: {
        json: {
          items: [
            { ...OBJECT_ORDER, columns: undefined },
            { ...OBJECT_ORDER, id: "mv_daily", name: "daily", kind: "materialized_view", columns: undefined },
          ],
        },
      },
      [`GET ${WS}/objects/tbl_order`]: {
        json: { ...OBJECT_ORDER, columns: OBJECT_ORDER.columns.map((c) => ({ ...c, masked: c.name === "amount" })) },
      },
      [`GET ${WS}/schemas/sch_ops/objects`]: { json: { items: [] } },
    },
  );
  const tree = page.getByRole("tree");
  const row = (name: string) => tree.locator(".k-tree-item").filter({ has: page.getByText(name, { exact: true }) });
  // The first catalog is open; which of its schemas to open is the person's choice.
  await expect(row("ops")).toBeVisible();
  await expect(row("order")).toHaveCount(0);
  await row("ops").click();
  await expect(tree.getByText("Empty, or nothing you can see.")).toBeVisible();
  await row("ops").click();
  await row("sales").click();
  await expect(row("daily")).toContainText("materialized view");
  await expect(tree.getByText("materialized_view")).toHaveCount(0);
  await row("order").click();
  await expect(row("amount").getByText("masked", { exact: true })).toHaveAttribute(
    "title",
    "You see this column masked.",
  );
  // The chosen row has the button; the others do not.
  await row("daily").click();
  const insert = tree.getByRole("button", { name: "Insert daily" });
  await expect(tree.getByRole("button", { name: /^Insert / })).toHaveCount(1);
  await fitsEverywhere(page, row("daily"), { from: 1024 });
  await page.setViewportSize({ width: 1440, height: 900 });
  const editor = page.getByRole("textbox", { name: "SQL statement" });
  await typeSql(page, "SELECT * FROM ");
  await insert.click();
  await expect(editor).toHaveText("SELECT * FROM main.sales.daily");
  // A double click on the button is two presses of it, not a third insert from the row below it.
  await typeSql(page, "x ");
  await insert.dblclick();
  await expect(editor).toHaveText("x main.sales.dailymain.sales.daily");
});

test("Show more is a row of the catalog tree: the arrow keys reach it and Enter reads the next page", async ({
  page,
}) => {
  const schema = (name: string) => ({ ...(SCHEMAS.cat_main as { items: Json[] }).items[0], id: `sch_${name}`, name });
  await open(page);
  await page.route(
    (url) => url.pathname === `${WS}/catalogs/cat_main/schemas`,
    (route) =>
      route.fulfill({
        json: new URL(route.request().url()).searchParams.get("page_token")
          ? { items: [schema("west")] }
          : { items: [schema("east")], next_page_token: "p2" },
      }),
  );
  await page.reload();
  const tree = page.getByRole("tree");
  const main = tree.getByRole("treeitem", { name: /^main/ }).first();
  const more = tree.getByRole("treeitem", { name: "Show more" });
  await expect(more).toHaveAttribute("aria-level", "2");
  await main.focus();
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("ArrowDown");
  await expect(more).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(tree.getByRole("treeitem", { name: /^west/ })).toBeVisible();
  await expect(more).toHaveCount(0);
  // The row above takes the focus and the one Tab stop of the row that is gone.
  await expect(tree.getByRole("treeitem", { name: /^east/ })).toBeFocused();
  await expect(tree.locator('[role="treeitem"][tabindex="0"]')).toHaveCount(1);
});

test("the focus stays in the catalog tree when Try again reads the page that failed", async ({ page }) => {
  const schema = (name: string) => ({ ...(SCHEMAS.cat_main as { items: Json[] }).items[0], id: `sch_${name}`, name });
  let refuse = true;
  await open(page);
  await page.route(
    (url) => url.pathname === `${WS}/catalogs/cat_main/schemas`,
    (route) => {
      if (!new URL(route.request().url()).searchParams.get("page_token"))
        return route.fulfill({ json: { items: [schema("east")], next_page_token: "p2" } });
      if (refuse) return route.fulfill({ status: 403, json: { error: { code: "KRISHIV_FORBIDDEN", message: "no" } } });
      return route.fulfill({ json: { items: [schema("west")] } });
    },
  );
  await page.reload();
  const tree = page.getByRole("tree");
  await tree.getByRole("button", { name: "Show more" }).click();
  const retry = tree.getByRole("treeitem", { name: /Try again/ });
  await expect(retry).toBeFocused();
  refuse = false;
  await page.keyboard.press("Enter");
  await expect(tree.getByRole("treeitem", { name: /^west/ })).toBeVisible();
  await expect(tree.getByRole("treeitem", { name: /^east/ })).toBeFocused();
});

test("the tree opens the way to the tables where there is one way, and what is closed stays closed", async ({
  page,
}) => {
  const [sales] = (SCHEMAS.cat_main as { items: Json[] }).items;
  await open(page, {}, { [`GET ${WS}/catalogs/cat_main/schemas`]: { json: { items: [sales] } } });
  const tree = page.getByRole("tree");
  const item = (name: RegExp) => tree.getByRole("treeitem", { name }).first();
  await expect(item(/^order/)).toBeVisible();
  await expect(item(/^samples/)).toHaveAttribute("aria-expanded", "false");
  await item(/^sales/).focus();
  await page.keyboard.press("ArrowLeft");
  await page.keyboard.press("ArrowLeft");
  await page.keyboard.press("ArrowLeft");
  await expect(item(/^main/)).toHaveAttribute("aria-expanded", "false");
  await page.keyboard.press("ArrowRight");
  await expect(item(/^sales/)).toHaveAttribute("aria-expanded", "false");
});
