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
  await fitsEverywhere(page, row);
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
  await fitsEverywhere(page, note);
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
  await row("main").click();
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
  await fitsEverywhere(page, row("daily"));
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
  const tree = page.getByRole("tree");
  const main = tree.getByRole("treeitem", { name: /^main/ }).first();
  await main.focus();
  await page.keyboard.press("ArrowRight");
  const more = tree.getByRole("treeitem", { name: "Show more" });
  await expect(more).toHaveAttribute("aria-level", "2");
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
  const tree = page.getByRole("tree");
  await tree.getByRole("treeitem", { name: /^main/ }).first().focus();
  await page.keyboard.press("ArrowRight");
  await tree.getByRole("button", { name: "Show more" }).click();
  const retry = tree.getByRole("treeitem", { name: /Try again/ });
  await expect(retry).toBeFocused();
  refuse = false;
  await page.keyboard.press("Enter");
  await expect(tree.getByRole("treeitem", { name: /^west/ })).toBeVisible();
  await expect(tree.getByRole("treeitem", { name: /^east/ })).toBeFocused();
});
