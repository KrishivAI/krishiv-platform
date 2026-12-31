// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Data page: the tables by schema, and one beside the list, or as a page of its own on a phone.
import { expect, test, type Page } from "@playwright/test";
import { axe, open, refusal } from "./catalog-page";
import { FILES_PAGE, GRANTS, NO_VOLUMES, type Overrides } from "./stubs";
import { TABLE_HISTORY } from "./table-history";
import { fitsEverywhere } from "./widths";

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const LIST = "/w/acme/catalog";
const TABLE: Overrides = {
  ...TABLE_HISTORY,
  [`GET ${W}/grants`]: { json: GRANTS },
  [`GET ${W}/lineage/used-by`]: {
    json: { items: [{ node: "vw_daily", kind: "view", name: "main.sales.daily", how: "read" }] },
  },
};
const details = (page: Page) => page.getByRole("complementary", { name: "order", exact: true });
const row = (page: Page) => page.getByRole("main").getByRole("button", { name: "order", exact: true });

test("lists the tables under their schema, with how many rows and when they last changed", async ({ page }) => {
  await open(page, LIST, TABLE);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Data");
  const sales = page.getByRole("region", { name: "sales", exact: true });
  const order = page.getByRole("button", { name: "order", exact: true });
  await expect(sales.getByRole("listitem").filter({ has: order })).toContainText(
    "1.5 million rows, updated November 5",
  );
  await expect(page.getByRole("link", { name: "Add data" })).toHaveAttribute("href", "/w/acme/catalog/__new-table");
  await axe(page);
});

test("a table opens beside the list, and closing it leads back to its row", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, LIST, TABLE);
  await row(page).click();
  await expect(page).toHaveURL(`${LIST}?open=tbl_order`);
  await expect(row(page)).toHaveAttribute("aria-current", "true");
  const facts = details(page);
  await expect(facts).toContainText("1.5 million");
  await expect(facts).toContainText("main.sales.daily");
  await expect(facts.getByRole("table", { name: "Columns" }).getByRole("row")).toHaveText([
    /Name\s*Type/,
    /order_id\s*bigint/,
    /amount\s*decimal\(12,2\)/,
  ]);
  await expect(facts.getByRole("link", { name: "Open" })).toHaveAttribute("href", "/w/acme/catalog/main/sales/order");
  await axe(page);
  await facts.getByRole("button", { name: "Close" }).click();
  await expect(page).toHaveURL(LIST);
  await expect(details(page)).toHaveCount(0);
  await expect(row(page)).toBeFocused();
});

test("on a phone a table is a page of its own, and back leads to the list", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page, LIST, TABLE);
  await row(page).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("order");
  await expect(row(page)).toHaveCount(0);
  const query = await page.getByRole("button", { name: "Query" }).boundingBox();
  expect(query?.y, "Query is in reach of the thumb").toBeGreaterThan(600);
  await page.getByRole("link", { name: "Data", exact: true }).first().click();
  await expect(page).toHaveURL(LIST);
  await expect(row(page)).toBeVisible();
});

test("Query opens a query of the table", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  const stubs = await open(page, `${LIST}?open=tbl_order`, TABLE);
  await details(page).getByRole("button", { name: "Query" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql/);
  expect(stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith("/queries"))).toEqual([]);
});

test("a new workspace says what to do, with one button and no tree", async ({ page }) => {
  const row = { owner: "usr_asha", created_at: "2026-11-02T09:00:00Z", version: 1, comment: null };
  const shared = { id: "sch_shared", catalog_id: "cat_main", name: "shared", personal_of: null, ...row };
  const [volume] = (FILES_PAGE[`GET ${W}/schemas/sch_ops/objects`] as { json: { items: object[] } }).json.items;
  const mine = { id: "sch_asha", catalog_id: "cat_main", name: "asha", personal_of: "usr_asha", ...row };
  await open(page, LIST, {
    [`GET ${W}/catalogs`]: { json: { items: [{ id: "cat_main", name: "acme", kind: "managed", ...row }] } },
    [`GET ${W}/catalogs/cat_main/schemas`]: { json: { items: [shared, mine] } },
    [`GET ${W}/schemas/sch_shared/objects`]: { json: { items: [] } },
    // The volume everybody has of their own is no reason to show the tree.
    [`GET ${W}/schemas/sch_asha/objects`]: {
      json: { items: [{ ...volume, id: "vol_mine", name: "files", full_name: "acme.asha.files" }] },
    },
  });
  await expect(page.getByRole("heading", { name: "No tables yet" })).toBeVisible();
  await expect(page.getByText("Add a file from this computer and it becomes a table.")).toBeVisible();
  await expect(page.getByRole("link", { name: "Add data" })).toHaveCount(1);
  await expect(page.getByRole("tree")).toHaveCount(0);
  await axe(page);
});

test("a volume somebody made in a schema of their own keeps the tree in reach", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  const row = { owner: "usr_asha", created_at: "2026-11-02T09:00:00Z", version: 1, comment: null };
  const [volume] = (FILES_PAGE[`GET ${W}/schemas/sch_ops/objects`] as { json: { items: object[] } }).json.items;
  const mine = { id: "sch_asha", catalog_id: "cat_main", name: "asha", personal_of: "usr_asha", ...row };
  const made = (name: string) => ({ ...volume, id: `vol_${name}`, name, full_name: `acme.asha.${name}` });
  await open(page, LIST, {
    [`GET ${W}/catalogs`]: { json: { items: [{ id: "cat_main", name: "acme", kind: "managed", ...row }] } },
    [`GET ${W}/catalogs/cat_main/schemas`]: { json: { items: [mine] } },
    [`GET ${W}/schemas/sch_asha/objects`]: { json: { items: [made("files"), made("photos")] } },
  });
  await expect(page.getByRole("heading", { name: "No tables yet" })).toBeVisible();
  await expect(page.getByRole("tree").getByRole("link", { name: "acme" })).toBeVisible();
});

test("without tables, what else there is stays in reach by the tree and the search", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, LIST, NO_VOLUMES);
  await expect(page.getByRole("heading", { name: "No tables yet" })).toBeVisible();
  await expect(page.getByRole("link", { name: "Add data" })).toHaveCount(1);
  await expect(page.getByRole("tree").getByRole("link", { name: "main" })).toBeVisible();
  await axe(page);
});

test("a schema that cannot be read says so in its own section, and the others stay", async ({ page }) => {
  await open(page, LIST, { ...TABLE, [`GET ${W}/schemas/sch_ops/objects`]: refusal(503, "unavailable") });
  // A read is tried again twice before it counts as failed.
  await expect(page.getByRole("region", { name: "ops", exact: true }).getByRole("alert")).toBeVisible({
    timeout: 10_000,
  });
  await expect(row(page)).toBeVisible();
  await expect(page.getByRole("heading", { name: "No tables yet" })).toHaveCount(0);
});

test("a table that is gone says so, and the list stays", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, `${LIST}?open=tbl_old`, { ...TABLE, [`GET ${W}/objects/tbl_old`]: refusal(404, "not_found") });
  await expect(page.getByText("This table is not here")).toBeVisible();
  await expect(row(page)).toBeVisible();
});

test("the list fits every width", async ({ page }) => {
  await open(page, LIST, TABLE);
  await fitsEverywhere(page, row(page));
});
