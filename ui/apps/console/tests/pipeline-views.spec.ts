// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The list of materialized views: what it shows, its filters in the address, pages without a row, and every width.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { NOW, stubApi, type Overrides } from "./stubs";
import { VIEWS as ITEMS, VIEWS_API as API } from "./stubs-datasets";
import { fitsEverywhere } from "./widths";

const LIST = "/w/acme/pipelines/views";
async function open(page: Page, overrides: Overrides, path = LIST) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}
const table = (page: Page) => page.getByRole("table", { name: "List of materialized views" });
const asked = (stubs: Awaited<ReturnType<typeof open>>) =>
  stubs.sent.filter((s) => s.path.endsWith("/datasets")).map((s) => new URL(s.request.url()).searchParams);

test("the pipelines page leads to the list, which leads to a view's updates and its pipeline", async ({ page }) => {
  await open(page, { [API]: { json: { items: ITEMS } } }, "/w/acme/pipelines");
  await page.getByRole("link", { name: "Materialized views" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toContainText("Materialized views");
  await expect(table(page).getByRole("link", { name: "main.sales.orders_by_day" })).toHaveAttribute(
    "href",
    "/w/acme/catalog/main/sales/orders_by_day?tab=updates",
  );
  const first = table(page).getByRole("row").nth(1);
  await expect(first).toContainText("Up to date");
  await expect(first).toContainText("Updating now");
  await expect(first).toContainText("Only what changed");
  await expect(first.getByRole("link", { name: "orders_daily" })).toHaveAttribute(
    "href",
    "/w/acme/pipelines/pl_orders",
  );
  await expect(table(page).getByRole("row").nth(2)).toContainText("Never");
});

test("fits every screen, light and dark", async ({ page }) => {
  await open(page, { [API]: { json: { items: ITEMS } } });
  await expect(table(page).getByRole("row")).toHaveCount(3);
  await fitsEverywhere(page, page.getByRole("main"));
});

test("the search and the kind are in the address and are sent", async ({ page }) => {
  const stubs = await open(page, { [API]: { json: { items: ITEMS } } }, `${LIST}?q=orders`);
  await expect(page.getByRole("searchbox", { name: "Search by name" })).toHaveValue("orders");
  await page.getByRole("combobox", { name: "Kind" }).selectOption("Streaming table");
  await expect(page).toHaveURL(/q=orders&kind=streaming_table$/);
  await expect.poll(() => asked(stubs).at(-1)?.get("kind")).toBe("streaming_table");
  expect(asked(stubs).at(-1)?.get("q")).toBe("orders");
});

test("a first page without a row that names a next one is read on", async ({ page }) => {
  const overrides: Overrides = { [API]: { json: { items: [], next_page_token: "more" } } };
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  page.on("request", (r) => {
    if (r.url().includes("/datasets?")) overrides[API] = { json: { items: ITEMS } };
  });
  await page.goto(LIST);
  await expect(table(page).getByRole("row")).toHaveCount(3);
  expect(asked(stubs).length).toBeGreaterThan(0);
});

test("no view at all, and a list that could not be read, say so", async ({ page }) => {
  const overrides: Overrides = { [API]: { json: { items: [] } } };
  await open(page, overrides);
  await expect(page.getByText("No materialized views yet.")).toBeVisible();
  overrides[API] = { status: 500, json: ERROR("internal") };
  await page.reload();
  await expect(page.getByRole("main").getByRole("alert")).toBeVisible();
});
