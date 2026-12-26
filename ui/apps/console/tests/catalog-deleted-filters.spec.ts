// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The filters of Recently deleted.
import { expect, test } from "@playwright/test";
import { open, DROPPED, row } from "./catalog-page";

test.describe("Recently deleted filters", () => {
  const droppedCalls = (stubs: Awaited<ReturnType<typeof open>>) =>
    stubs.sent
      .filter((s) => s.method === "GET" && s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped")
      .map((s) => {
        const q = new URL(s.request.url()).searchParams;
        return { kind: q.get("kind"), within: q.get("within") };
      });
  const ORDERS_ONLY = { retention_days: 7, items: DROPPED.items.filter((i) => i.within === "sch_sales") };

  test("by kind: the menu sets ?kind= and the list is read again with it", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
    });
    const kind = page.getByLabel("Kind");
    await expect(kind).toHaveValue("");
    await kind.selectOption({ label: "Tables" });
    await expect(page).toHaveURL(/\/catalog\/__deleted\?kind=table$/);
    await expect.poll(() => droppedCalls(stubs).at(-1)).toEqual({ kind: "table", within: null });
    // Back to all kinds: no filter in the address; the unfiltered list (already read) is shown again.
    await kind.selectOption({ label: "All kinds" });
    await expect(page).toHaveURL(/\/catalog\/__deleted$/);
    await expect(page.getByRole("list", { name: "Recently deleted" }).getByRole("listitem")).toHaveCount(2);
    expect(droppedCalls(stubs).every((c) => c.within === null)).toBe(true);
  });

  test("Show more brings the older drops, the ones nearest their purge", async ({ page }) => {
    const [first, ...rest] = DROPPED.items.filter((i) => !i.within);
    const older = { ...(rest[0] ?? first), id: "tbl_older", name: "main.raw.older" };
    await open(page, "/w/acme/catalog/__deleted");
    await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped?*", (route) => {
      const next = new URL(route.request().url()).searchParams.get("page_token") === "p2";
      return route.fulfill({
        json: { retention_days: 7, items: [next ? older : first], ...(next ? {} : { next_page_token: "p2" }) },
      });
    });
    await page.reload();
    const rows = page.getByRole("list", { name: "Recently deleted" }).getByRole("listitem");
    await expect(rows).toHaveCount(1);
    await page.getByRole("button", { name: "Show more" }).click();
    await expect(rows).toHaveCount(2);
    await expect(rows.last()).toContainText("main.raw.older");
    await expect(page.getByRole("button", { name: "Show more" })).toHaveCount(0);
  });

  test("a failed Show more keeps the rows, and Retry reads only the next page", async ({ page }) => {
    const [first, ...rest] = DROPPED.items.filter((i) => !i.within);
    const older = { ...(rest[0] ?? first), id: "tbl_older", name: "main.raw.older" };
    const stubs = await open(page, "/w/acme/catalog/__deleted");
    // The first load's read is sent and has landed before the route counts reads: only the reload's are counted.
    await expect.poll(() => droppedCalls(stubs).length).toBe(1);
    await page.waitForLoadState("networkidle");
    const tokens: (string | null)[] = [];
    await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped?*", (route) => {
      const token = new URL(route.request().url()).searchParams.get("page_token");
      tokens.push(token);
      if (token === null) return route.fulfill({ json: { retention_days: 7, items: [first], next_page_token: "p2" } });
      // A 4xx: the client does not retry it by itself.
      if (tokens.filter((t) => t === "p2").length === 1) {
        return route.fulfill({
          status: 400,
          json: { error: { code: "invalid_request", message: "The page token has expired.", support_id: "stub-400" } },
        });
      }
      return route.fulfill({ json: { retention_days: 7, items: [older] } });
    });
    await page.reload();
    const rows = page.getByRole("list", { name: "Recently deleted" }).getByRole("listitem");
    await page.getByRole("button", { name: "Show more" }).click();
    await expect(page.getByRole("alert")).toBeVisible();
    await expect(rows).toHaveCount(1);
    await page.getByRole("alert").getByRole("button", { name: "Try again" }).click();
    await expect(rows).toHaveCount(2);
    await expect(page.getByRole("alert")).toHaveCount(0);
    expect(tokens).toEqual([null, "p2", "p2"]);
  });

  test("an unknown kind in the address is ignored", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/__deleted?kind=tables", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
    });
    await expect(page.getByLabel("Kind")).toHaveValue("");
    expect(droppedCalls(stubs)).toEqual([{ kind: null, within: null }]);
  });

  test("a dropped schema's tree on its own: 'with it' opens ?within=, Show everything leaves it", async ({ page }) => {
    await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
    });
    const within: (string | null)[] = [];
    await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped?*within=*", (route) => {
      within.push(new URL(route.request().url()).searchParams.get("within"));
      return route.fulfill({ json: ORDERS_ONLY });
    });
    await row(page, "main.sales").getByRole("link", { name: "1 object with it" }).click();
    await expect(page).toHaveURL(/\?within=sch_sales&name=main\.sales$/);
    await expect(page.getByText("Only what was dropped inside main.sales.")).toBeVisible();
    const rows = page.getByRole("list", { name: "Recently deleted" }).getByRole("listitem");
    await expect(rows).toHaveCount(1);
    await expect(rows.first()).toContainText("main.sales.orders");
    expect(within).toEqual(["sch_sales"]);
    await page.getByRole("link", { name: "Show everything" }).click();
    await expect(page).toHaveURL(/\/catalog\/__deleted$/);
    await expect(rows).toHaveCount(2);
  });

  test("a live folder's rows: ?parent= is sent and named; a row whose schema is still deleted has no Undrop", async ({
    page,
  }) => {
    const stubs = await open(page, "/w/acme/catalog/__deleted?parent=sch_sales&name=main.sales", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: ORDERS_ONLY },
    });
    await expect(page.getByText("Only what was dropped inside main.sales.")).toBeVisible();
    const parents = stubs.sent
      .filter((s) => s.method === "GET" && s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped")
      .map((s) => new URL(s.request.url()).searchParams.get("parent"));
    expect(parents).toEqual(["sch_sales"]);
    const orders = row(page, "main.sales.orders");
    await expect(orders.getByRole("button", { name: "Undrop" })).toBeDisabled();
    await expect(orders.getByText("Its schema or catalog is still deleted. Undrop that first.")).toBeVisible();
  });

  test("a name the rows are not under is not shown: the line says one catalog or schema", async ({ page }) => {
    await open(page, "/w/acme/catalog/__deleted?within=sch_sales&name=prod.finance", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: ORDERS_ONLY },
    });
    await expect(page.getByText("Only what was dropped inside one catalog or schema.")).toBeVisible();
    await expect(page.getByText("prod.finance")).toHaveCount(0);
  });

  test("nothing matches: says so and offers everything", async ({ page }) => {
    await open(page, "/w/acme/catalog/__deleted?kind=volume", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: { retention_days: 7, items: [] } },
    });
    await expect(page.getByText("Nothing deleted matches")).toBeVisible();
    await expect(page.getByRole("link", { name: "Show everything" }).first()).toHaveAttribute(
      "href",
      "/w/acme/catalog/__deleted",
    );
  });
});
