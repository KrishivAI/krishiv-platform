// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A table's page: its head, Columns, Details and its comment.
import { expect, test } from "@playwright/test";
import { NOW, OBJECT_ORDER, stubApi } from "./stubs";
import { fitsEverywhere } from "./widths";
import { open, refusal, axe, fromMenu, tab, tabs, shownPart, factOf, ORDER_PAGE, LOOKUP } from "./catalog-page";
import { TABLE_HISTORY } from "./table-history";

test.describe("Catalog explorer and object pages", () => {
  test("Columns: name, type and comment; a masked column says 'masked for you' and never shows values", async ({
    page,
  }) => {
    const masked = { name: "email", type: "string", nullable: true, comment: null, masked: true };
    await open(page, `${ORDER_PAGE}?tab=columns`, {
      ...LOOKUP,
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_order": {
        json: { ...OBJECT_ORDER, columns: [...OBJECT_ORDER.columns, masked] },
      },
    });
    const rows = shownPart(page).getByRole("listitem");
    await expect(rows).toHaveCount(3);
    await expect(rows.first()).toContainText("order_id");
    await expect(rows.first()).toContainText("bigint");
    await expect(rows.first()).toContainText("not null");
    await expect(rows.first()).toContainText("The order's key.");
    await expect(rows.nth(1)).not.toContainText("null");
    await expect(rows.nth(2)).toContainText("email");
    await expect(rows.nth(2)).toContainText("masked for you");
  });

  test("Columns: a wide table is searched by name, type or comment", async ({ page }) => {
    const wide = Array.from({ length: 14 }, (_, n) => ({
      name: `col_${n}`,
      type: n === 9 ? "timestamp" : "string",
      nullable: true,
      comment: n === 4 ? "Postcode" : null,
      masked: false,
    }));
    await open(page, `${ORDER_PAGE}?tab=columns`, {
      ...LOOKUP,
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_order": { json: { ...OBJECT_ORDER, columns: wide } },
    });
    const panel = shownPart(page);
    const search = panel.getByRole("searchbox", { name: "Find a column" });
    await expect(panel.getByRole("listitem")).toHaveCount(14);
    await search.fill("postcode");
    await expect(panel.getByRole("listitem")).toHaveCount(1);
    await expect(panel.getByRole("listitem")).toContainText("col_4");
    await search.fill("nothing like it");
    await expect(panel.getByRole("heading", { name: "No column matches" })).toBeVisible();
    await axe(page);
    await panel.getByRole("button", { name: "Clear the search" }).click();
    await expect(panel.getByRole("listitem")).toHaveCount(14);
    await fitsEverywhere(page, page.getByRole("main"));
  });

  test("Columns: a narrow table has no search", async ({ page }) => {
    await open(page, `${ORDER_PAGE}?tab=columns`, LOOKUP);
    await expect(shownPart(page).getByRole("listitem")).toHaveCount(2);
    await expect(shownPart(page).getByRole("searchbox")).toHaveCount(0);
  });

  test("Details: the table's own fields, format first, a size in byte units", async ({ page }) => {
    await open(page, `${ORDER_PAGE}?tab=details`, LOOKUP);
    await expect(tab(page, "Details")).toHaveAttribute("aria-current", "page");
    const panel = shownPart(page);
    const own = panel.locator("dl").last();
    await expect(own.locator("dt")).toHaveText(["Format", "Managed", "Location", "Size", "Created", "Updated"]);
    await expect(own.locator("dd").first()).toHaveText("iceberg");
    await expect(own.locator("dd").nth(3)).toContainText("2.4 MiB");
  });

  test("comment: PATCH with If-Match on the version shown", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, {
      ...LOOKUP,
      "PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_order": {
        json: { ...OBJECT_ORDER, comment: "Orders, one row each.", version: 2 },
      },
    });
    await fromMenu(page, "Edit comment");
    await page.getByLabel("Comment").fill("Orders, one row each.");
    await page.getByRole("button", { name: "Save" }).click();
    await expect(page.getByRole("status").filter({ hasText: "Comment saved." })).toBeVisible();
    await expect(page.getByText("Orders, one row each.")).toBeVisible();
    const patch = stubs.sent.find((s) => s.method === "PATCH");
    expect(patch?.request.headers()["if-match"]).toBe('"1"');
    expect(patch?.request.postDataJSON()).toEqual({ comment: "Orders, one row each." });
  });

  test("comment: Edit comment chosen before the table is read opens the field when it is", async ({ page }) => {
    let answer = () => {};
    const held = new Promise<void>((resolve) => (answer = resolve));
    const stubs = await stubApi(page, LOOKUP);
    await page.route(
      (url) => url.pathname.endsWith("/objects/tbl_order"),
      async (route) => {
        await held;
        await route.fallback();
      },
    );
    await page.goto(ORDER_PAGE);
    await fromMenu(page, "Edit comment");
    await expect(page.getByLabel("Comment")).toHaveCount(0);
    answer();
    await expect(page.getByLabel("Comment")).toBeFocused();
    await stubs.settled();
  });

  test("comment: Edit comment chosen again keeps what was typed", async ({ page }) => {
    await open(page, ORDER_PAGE, LOOKUP);
    await fromMenu(page, "Edit comment");
    await page.getByLabel("Comment").fill("Half a sen");
    await fromMenu(page, "Edit comment");
    await expect(page.getByLabel("Comment")).toHaveValue("Half a sen");
  });

  test("comment: a 412 shows 'Changed since you opened it' and Reload reads the object again", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, {
      ...LOOKUP,
      "PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_order": refusal(412, "conflict"),
    });
    await fromMenu(page, "Edit comment");
    await page.getByLabel("Comment").fill("Mine");
    await page.getByRole("button", { name: "Save" }).click();
    await expect(page.getByText("Changed since you opened it")).toBeVisible();
    // What was typed stays on the page.
    await expect(page.getByLabel("Comment")).toHaveValue("Mine");
    await page.getByRole("button", { name: "Reload" }).click();
    await expect(page.getByText("Changed since you opened it")).toHaveCount(0);
    expect(
      stubs.sent.filter(
        (s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_order" && s.method === "GET",
      ),
    ).toHaveLength(2);
  });

  test("comment: a version read during the edit is not the one sent; Reload takes it and keeps what was typed", async ({
    page,
  }) => {
    const order = { ...OBJECT_ORDER, version: 1 };
    const stubs = await open(page, ORDER_PAGE, {
      ...LOOKUP,
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_order": { json: order },
      "PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_order": refusal(412, "conflict"),
    });
    await fromMenu(page, "Edit comment");
    await page.getByLabel("Comment").fill("Mine");
    const reads = () =>
      stubs.sent.filter(
        (s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_order" && s.method === "GET",
      ).length;
    const before = reads();
    Object.assign(order, { version: 2, comment: "Theirs" });
    // Back to the tab a minute later: what is stale is read again.
    await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
    await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
    await expect.poll(reads).toBeGreaterThan(before);
    await page.getByRole("button", { name: "Save" }).click();
    await expect(page.getByText("Changed since you opened it")).toBeVisible();
    await page.getByRole("button", { name: "Reload" }).click();
    await expect(page.getByText("Changed since you opened it")).toHaveCount(0);
    await expect(page.getByLabel("Comment")).toHaveValue("Mine");
    await page.getByRole("button", { name: "Save" }).click();
    await expect(page.getByText("Changed since you opened it")).toBeVisible();
    expect(stubs.sent.filter((s) => s.method === "PATCH").map((s) => s.request.headers()["if-match"])).toEqual([
      '"1"',
      '"2"',
    ]);
  });

  test("a table's head: the way back, Query with the table, and the rest in one menu", async ({ page }) => {
    // This reader may share the table.
    await open(page, ORDER_PAGE, {
      ...LOOKUP,
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain": { json: { allowed: true, chain: [] } },
    });
    const main = page.getByRole("main");
    await expect(main.getByRole("link", { name: "sales", exact: true })).toHaveAttribute(
      "href",
      "/w/acme/catalog/main/sales",
    );
    await expect(main.locator(".k-badge")).toHaveCount(0);
    await expect(main.getByRole("link", { name: "Query", exact: true })).toHaveAttribute(
      "href",
      /^\/w\/acme\/sql\/?\?from=main\.sales\.order$/,
    );
    await page.getByRole("button", { name: "More actions: main.sales.order" }).click();
    await expect(page.getByRole("menuitem")).toHaveText([
      "Share",
      "Copy link",
      "Copy name",
      "Edit comment",
      "Health",
      "Branches",
      "Details",
      "Rename",
      "Drop",
    ]);
    await axe(page);
    await page.getByRole("menuitem", { name: "Details" }).click();
    await expect(page).toHaveURL(/\?tab=details$/);
    await expect(tab(page, "Details")).toHaveAttribute("aria-current", "page");
  });

  test("a table the reader may see but not read has no Query button", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, {
      ...LOOKUP,
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain": { json: { allowed: false, chain: [] } },
    });
    await stubs.settled();
    await expect(page.getByRole("button", { name: "More actions: main.sales.order" })).toBeVisible();
    await expect(page.getByRole("link", { name: "Query", exact: true })).toHaveCount(0);
    await tab(page, "Data").click();
    await expect(page.getByText("You can see this table, but not its rows")).toBeVisible();
    expect(stubs.sent.filter((s) => s.path.endsWith("/statements"))).toHaveLength(0);
    await fromMenu(page, "Details");
    await expect(factOf(page, "You can")).toHaveText("See it, not its data");
  });

  test("the facts say what the reader may do, and claim nothing when that cannot be read", async ({ page }) => {
    await open(page, `${ORDER_PAGE}?tab=details`, LOOKUP);
    await expect(factOf(page, "You can")).toHaveText("Read the data");
    const failed = await open(page, `${ORDER_PAGE}?tab=details`, {
      ...LOOKUP,
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain": { status: 500, json: {} },
    });
    await failed.settled();
    await expect(factOf(page, "Owner")).toBeVisible();
    await expect(factOf(page, "You can")).toHaveCount(0);
  });

  test("a table opens on its columns, under what it is, how big it is and when it last changed", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, { ...LOOKUP, ...TABLE_HISTORY });
    await expect(tab(page, "Columns")).toHaveAttribute("aria-current", "page");
    await expect(tabs(page)).toHaveText(["Columns", "Data", "History", "Lineage", "Access"]);
    await expect(shownPart(page).getByRole("listitem")).toHaveCount(2);
    const main = page.getByRole("main");
    await expect(main.getByText("One row per order.")).toBeVisible();
    await expect(main.locator(".k-page-head")).toContainText(/[\d,.]+( million)? rows\. Updated /);
    // Nothing is run before the rows are asked for.
    expect(stubs.sent.filter((s) => s.path.endsWith("/statements"))).toHaveLength(0);
  });

  test("on a phone Query stands under the thumb, once", async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await open(page, ORDER_PAGE, LOOKUP);
    const query = page.getByRole("link", { name: "Query", exact: true });
    await expect(query).toHaveCount(1);
    await expect(query).toBeInViewport({ ratio: 1 });
    const box = await query.boundingBox();
    expect(box?.width ?? 0).toBeGreaterThan(300);
    expect(box?.height ?? 0).toBeGreaterThanOrEqual(44);
  });

  test.fixme("Details: snapshots and the time-travel period once the catalog API names their fields", () => {});

  test.fixme("schema and catalog pages: storage and quotas", () => {});

  for (const width of [360, 390])
    test(`all five tabs stand in one row at ${width} px, none cut`, async ({ page }) => {
      await page.setViewportSize({ width, height: 844 });
      await open(page, ORDER_PAGE, LOOKUP);
      const row = page.locator(".k-page-tabs");
      await expect(row.locator(".k-tab")).toHaveCount(5);
      expect(await row.evaluate((el) => el.scrollWidth - el.clientWidth)).toBe(0);
    });
});
