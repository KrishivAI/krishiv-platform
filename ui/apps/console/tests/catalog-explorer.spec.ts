// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The catalog explorer, its tree, and the pages of a catalog and a schema.
import { expect, test } from "@playwright/test";
import { CAPABILITIES, ME, OBJECT_ORDER, searched } from "./stubs";
import { open, refusal, axe, tabs, facts, ORDER_PAGE, LOOKUP, COMMITS, lookupOf } from "./catalog-page";

test.describe("Catalog explorer and object pages", () => {
  test("an address with names reads the lookup once, then the object by id", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, LOOKUP);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("order");
    await expect(page.getByText("One row per order.")).toBeVisible();
    const lookups = stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup");
    expect(lookups.map((s) => new URL(s.request.url()).searchParams.get("name"))).toEqual(["main.sales.order"]);
    expect(
      stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_order"),
    ).toHaveLength(1);
    await expect(tabs(page)).toHaveText([
      "Overview",
      /^Columns\s*2$/,
      "Sample data",
      "History",
      "Health",
      "Branches",
      "Lineage",
      "Access",
      "Details",
    ]);
  });

  test("a name with a slash is one part of the address", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/main/sales/in%2Fout", LOOKUP);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("in/out");
    const asked = stubs.sent.find((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup");
    expect(new URL(asked?.request.url() ?? "").searchParams.get("name")).toBe("main.sales.`in/out`");
  });

  test("a name nobody can see is 'Not found, or not visible to you'", async ({ page }) => {
    await open(page, "/w/acme/catalog/main/sales/secret", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": refusal(404, "not_found"),
    });
    await expect(page.getByText("Not found, or not visible to you")).toBeVisible();
    await expect(page.getByRole("link", { name: "Back to Catalog" })).toHaveAttribute("href", "/w/acme/catalog");
  });

  test("a table that could not be read is not called missing", async ({ page }) => {
    await open(page, "/w/acme/catalog/main/sales/orders");
    await page.route(/\/api\/v1\/w\/[^/]+\/lookup/, (route) => route.abort());
    await page.reload();
    const state = page.getByRole("alert").filter({ hasText: "Check your connection" });
    await expect(state.getByRole("button", { name: "Try again" })).toBeVisible();
    await expect(page.getByText("Not found, or not visible to you")).toHaveCount(0);
  });

  test("the explorer lists the catalogs the person may use, each a link, with owner and schemas; the menu has Recently deleted", async ({
    page,
  }) => {
    await open(page, "/w/acme/catalog");
    const list = page.getByRole("table", { name: "Catalogs" });
    await expect(list.getByRole("link")).toHaveText(["main", "samples"]);
    await expect(list.getByRole("link", { name: "main" })).toHaveAttribute("href", "/w/acme/catalog/main");
    await expect(list.getByRole("columnheader")).toHaveText(["Name", "Type", "Owner", "Schemas", "Created"]);
    await expect(list.getByRole("row", { name: /^main/ }).getByRole("cell").nth(3)).toHaveText("2");
    // A registered database is not asked for its schemas.
    await expect(
      list
        .getByRole("row", { name: /^samples/ })
        .getByRole("cell")
        .nth(3),
    ).toHaveText("");
    await expect(page.getByText("2 catalogs")).toBeVisible();
    await page.getByRole("button", { name: "More actions: Catalog" }).click();
    await expect(page.getByRole("menuitem", { name: "Recently deleted" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/__deleted",
    );
  });

  test("a person without the settings pages reaches the tags they may use from the menu", async ({ page }) => {
    await open(page, "/w/acme/catalog", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
        json: { ...CAPABILITIES, pages: CAPABILITIES.pages.filter((p) => p !== "settings") },
      },
    });
    await page.getByRole("button", { name: "More actions: Catalog" }).click();
    await page.getByRole("menuitem", { name: "Tags" }).click();
    await expect(page).toHaveURL("/w/acme/settings/tags");
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Tags");
  });

  test("the filters are in the address, and one that matches nothing can be cleared", async ({ page }) => {
    await open(page, "/w/acme/catalog?type=foreign");
    const list = page.getByRole("table", { name: "Catalogs" });
    await expect(list.getByRole("link")).toHaveText(["samples"]);
    await expect(page.getByText("1 catalog", { exact: true })).toBeVisible();
    await page.getByLabel("Type").selectOption({ label: "Any" });
    await expect(page).toHaveURL("/w/acme/catalog");
    await expect(list.getByRole("link")).toHaveCount(2);
    await page.goto("/w/acme/catalog?owner=me&type=foreign");
    await expect(page.getByText("No catalog matches these filters.")).toBeVisible();
    await page.getByRole("button", { name: "Clear filters" }).click();
    await expect(page).toHaveURL("/w/acme/catalog");
    await expect(list.getByRole("link")).toHaveCount(2);
  });

  const CATALOGS_AT = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/catalogs";
  const row = (id: string, name: string, owner: string) => ({
    id,
    name,
    kind: "managed",
    comment: null,
    owner,
    created_at: "2026-11-02T09:00:00Z",
    version: 1,
  });
  const TWO_OWNERS = {
    [`GET ${CATALOGS_AT}`]: {
      json: {
        items: [row("cat_mine", "finance", ME.id), row("cat_ben", "sales", "usr_ben")],
      },
    },
  };

  test("Mine keeps the catalogs of the person signed in", async ({ page }) => {
    await open(page, "/w/acme/catalog", TWO_OWNERS);
    const list = page.getByRole("table", { name: "Catalogs" });
    await expect(list.getByRole("link")).toHaveText(["finance", "sales"]);
    await page.getByLabel("Mine").check();
    await expect(page).toHaveURL("/w/acme/catalog?owner=me");
    await expect(list.getByRole("link")).toHaveText(["finance"]);
    await expect(list.getByRole("row", { name: /^finance/ })).toContainText("You");
    await expect(page.getByText("1 catalog", { exact: true })).toBeVisible();
  });

  test("Mine does not say that nothing matches when the person could not be read", async ({ page }) => {
    await open(page, "/w/acme/catalog?owner=me", { ...TWO_OWNERS, "GET /api/v1/me": refusal(403, "forbidden") });
    const main = page.getByRole("main");
    await expect(main.getByRole("alert")).toBeVisible();
    await expect(page.getByText("No catalog matches these filters.")).toHaveCount(0);
    await expect(page.getByText("0 catalogs")).toHaveCount(0);
    await page.route("**/api/v1/me", (route) => route.fulfill({ json: ME }));
    await main.getByRole("button", { name: "Try again" }).click();
    await expect(page.getByRole("table", { name: "Catalogs" }).getByRole("link")).toHaveText(["finance"]);
  });

  const MAY_CREATE = {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
      json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, catalog: ["CREATE"] } },
    },
  };

  test("+ New's address opens the form and keeps the filters", async ({ page }) => {
    await open(page, "/w/acme/catalog?type=managed&new=catalog", MAY_CREATE);
    await expect(page.getByRole("dialog", { name: "New catalog" })).toBeVisible();
    await expect(page).toHaveURL("/w/acme/catalog?type=managed");
  });

  test("New catalog: from + New's address, a taken name, then the new catalog's page", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog?new=catalog", {
      ...MAY_CREATE,
      [`POST ${CATALOGS_AT}`]: {
        status: 409,
        json: { error: { code: "conflict", message: "a catalog with this name exists" } },
      },
    });
    const form = page.getByRole("dialog", { name: "New catalog" });
    await expect(form).toBeVisible();
    await expect(page).toHaveURL("/w/acme/catalog");
    await form.getByRole("button", { name: "Create catalog" }).click();
    await expect(form.getByRole("alert")).toBeVisible();
    expect(stubs.sent.filter((s) => s.method === "POST" && s.path === CATALOGS_AT)).toHaveLength(0);
    await form.getByLabel("Catalog name").fill("finance");
    await form.getByLabel("Comment (optional)").fill("Month end");
    await axe(page);
    await form.getByRole("button", { name: "Create catalog" }).click();
    await expect(form.getByRole("alert")).toBeVisible();
    expect(stubs.sent.find((s) => s.method === "POST" && s.path === CATALOGS_AT)?.request.postDataJSON()).toEqual({
      name: "finance",
      comment: "Month end",
    });
    await page.route(`**${CATALOGS_AT}`, (route) =>
      route.request().method() === "POST"
        ? route.fulfill({
            status: 201,
            json: {
              id: "cat_fin",
              name: "finance",
              kind: "managed",
              owner: "usr_x",
              created_at: "2026-12-27T06:00:00Z",
            },
          })
        : route.fallback(),
    );
    await form.getByRole("button", { name: "Create catalog" }).click();
    await expect(page).toHaveURL("/w/acme/catalog/finance");
  });

  test("without the right to create a catalog there is no New catalog", async ({ page }) => {
    await open(page, "/w/acme/catalog");
    await expect(page.getByRole("link", { name: "Load data" })).toBeVisible();
    await expect(page.getByRole("button", { name: "New catalog" })).toHaveCount(0);
  });

  test("find a table by name: Go to reads GET …/lookup once and opens the name it resolved to", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog", LOOKUP);
    await page.getByLabel("Go to", { exact: true }).fill("main.sales.order");
    await page.getByRole("search").getByRole("button", { name: "Open" }).click();
    await expect(page).toHaveURL("/w/acme/catalog/main/sales/order");
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("order");
    await expect(page.getByText("One row per order.")).toBeVisible();
    expect(stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup")).toHaveLength(1);
  });

  test("part of a name lists what holds it: arrows choose, Enter opens, no lookup is asked", async ({ page }) => {
    const names = searched(true, ["tbl_1", "table", "main.sales.orders_old"], ["tbl_o", "table", "main.sales.order"]);
    const stubs = await open(page, "/w/acme/catalog", { ...LOOKUP, ...names });
    const field = page.getByLabel("Go to", { exact: true });
    await field.fill("ord");
    const list = page.getByRole("listbox", { name: "Matching names" });
    await expect(list.getByRole("option")).toHaveText([
      /main\.sales\.orders_old\s*Table/,
      /main\.sales\.order\s*Table/,
    ]);
    await expect(page.getByText("More names match. Type more to narrow the list.")).toBeVisible();
    await field.press("Escape");
    await expect(list).toBeHidden();
    await field.press("ArrowDown");
    await field.press("ArrowDown");
    await expect(list.getByRole("option", { selected: true })).toContainText("main.sales.order");
    expect(stubs.sent.filter((s) => s.path.endsWith("/lookup"))).toEqual([]);
    await field.press("Enter");
    await expect(page).toHaveURL("/w/acme/catalog/main/sales/order");
  });

  test("a text that matches nothing visible says only that", async ({ page }) => {
    await open(page, "/w/acme/catalog", searched(false));
    await page.getByLabel("Go to", { exact: true }).fill("zzz");
    await expect(page.getByText("Nothing you can see matches “zzz”.")).toBeVisible();
  });

  test("Go to a name nobody can see says so and stays on the explorer", async ({ page }) => {
    await open(page, "/w/acme/catalog", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": refusal(404, "not_found"),
    });
    await page.getByLabel("Go to", { exact: true }).fill("main.secret.t");
    await page.getByRole("search").getByRole("button", { name: "Open" }).click();
    await expect(page.getByRole("alert")).toHaveText("No main.secret.t, or it is not visible to you.");
    await expect(page).toHaveURL("/w/acme/catalog");
  });

  test("the tree stands beside the page from 1024 pixels, in a drawer on a tablet, and not on a phone", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await open(page, ORDER_PAGE, LOOKUP);
    const browse = page.getByRole("button", { name: "Browse", exact: true });
    const side = page.getByRole("tree");
    await expect(side).toBeVisible();
    await expect(browse).toBeHidden();
    await page.setViewportSize({ width: 800, height: 1100 });
    await expect(side).toBeHidden();
    await browse.click();
    const drawer = page.getByRole("dialog", { name: "Catalog" });
    await expect(drawer.getByRole("tree")).toBeVisible();
    await axe(page);
    await drawer.getByRole("button", { name: "Close" }).click();
    await expect(drawer).toBeHidden();
    await expect(browse).toBeFocused();
    await page.setViewportSize({ width: 390, height: 844 });
    await expect(browse).toBeHidden();
    await expect(side).toBeHidden();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("order");
  });

  test("a catalog page: owner and comment, its schemas as links below it", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/main", lookupOf("cat_main", "catalog", "main"));
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("main");
    await expect(facts(page)).toContainText("Asha Rao");
    await expect(page.getByText("The workspace's own tables.")).toBeVisible();
    const list = page.getByRole("table", { name: "Schemas" });
    await expect(list.getByRole("link")).toHaveText(["sales", "ops"]);
    await expect(list.getByRole("link", { name: "sales" })).toHaveAttribute("href", "/w/acme/catalog/main/sales");
    expect(
      stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/catalogs/cat_main"),
    ).toHaveLength(1);
  });

  test("catalog, schema and table pages name the owner, from one read of the grants", async ({ page }) => {
    const grants = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/grants";
    for (const [path, lookup, object] of [
      ["/w/acme/catalog/main", lookupOf("cat_main", "catalog", "main"), "catalog/cat_main"],
      ["/w/acme/catalog/main/sales", lookupOf("sch_sales", "schema", "main.sales"), "schema/sch_sales"],
      [ORDER_PAGE, LOOKUP, "table/tbl_order"],
    ] as const) {
      const stubs = await open(page, path, lookup);
      await expect(facts(page)).toContainText("Asha Rao");
      await expect(page.getByRole("main")).not.toContainText("usr_asha");
      const asked = stubs.sent.filter((s) => s.method === "GET" && s.path === grants);
      expect(asked.map((s) => new URL(s.request.url()).searchParams.get("object"))).toEqual([object]);
      await page.unrouteAll({ behavior: "ignoreErrors" });
    }
  });

  test("an owner whose name cannot be read is shown by id", async ({ page }) => {
    const grants = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/grants";
    const lookup = lookupOf("cat_main", "catalog", "main");
    await open(page, "/w/acme/catalog/main?tab=grants", { ...lookup, [grants]: refusal(403, "permission_denied") });
    await expect(facts(page)).toContainText("usr_asha");
    // The refusal is told once, by the Access tab, which reads the same answer.
    const alert = page.getByRole("alert");
    await expect(alert).toContainText("permission_denied");
    await expect(alert).toHaveCount(1);
    await expect(facts(page)).toContainText("usr_asha");
  });

  test("an owner of a kind without grants is shown by id at once, and no grants are asked for", async ({ page }) => {
    const model = { ...OBJECT_ORDER, id: "mdl_churn", kind: "registered_model", name: "churn", columns: undefined };
    const stubs = await open(page, "/w/acme/catalog/main/sales/churn", {
      ...lookupOf("mdl_churn", "registered_model", "main.sales.churn"),
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/mdl_churn": {
        json: { ...model, full_name: "main.sales.churn", details: {} },
      },
    });
    await expect(facts(page)).toContainText("usr_asha");
    await stubs.idle();
    expect(stubs.sent.filter((s) => s.path.endsWith("/grants"))).toHaveLength(0);
  });

  test("a schema page lists its objects with their kind; a name with a space is one encoded part", async ({ page }) => {
    await open(page, "/w/acme/catalog/main/sales", lookupOf("sch_sales", "schema", "main.sales"));
    const list = page.getByRole("table", { name: "Objects" });
    await expect(list.getByRole("link")).toHaveText(["order", "daily totals", "tax"]);
    await expect(list.getByRole("row").filter({ hasText: "daily totals" })).toContainText("View");
    await expect(list.getByRole("link", { name: "daily totals" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/main/sales/daily%20totals",
    );
    await expect(list.getByRole("link", { name: "tax" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/main/sales/tax?kind=function",
    );
    await page.getByRole("button", { name: "More actions: main.sales" }).click();
    await expect(page.getByRole("menuitem", { name: "Recently deleted here" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/__deleted?parent=sch_sales&name=main.sales",
    );
  });

  test("a table and a function share a name: the table is shown, the function is a link with ?kind=", async ({
    page,
  }) => {
    const both = {
      items: [
        { id: "tbl_order", kind: "table", full_name: "main.sales.order" },
        { id: "fn_order", kind: "function", full_name: "main.sales.order" },
      ],
    };
    const stubs = await open(page, ORDER_PAGE, {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/tables/tbl_order/commits": { json: COMMITS },
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": { json: both },
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/fn_order": {
        json: { ...OBJECT_ORDER, id: "fn_order", kind: "function", comment: "Order number of a row." },
      },
    });
    // With `kind=` the server answers only that one.
    const kinds: (string | null)[] = [];
    await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup?*kind=*", (route) => {
      kinds.push(new URL(route.request().url()).searchParams.get("kind"));
      return route.fulfill({ json: { items: both.items.filter((i) => i.kind === kinds.at(-1)) } });
    });
    await expect(page.getByText("One row per order.")).toBeVisible();
    const other = page.getByRole("link", { name: "Function", exact: true });
    await expect(other).toHaveAttribute("href", "?kind=function");
    await other.click();
    await expect(page).toHaveURL(`${ORDER_PAGE}?kind=function`);
    await expect(page.getByText("Order number of a row.")).toBeVisible();
    await expect(page.getByRole("link", { name: "Function", exact: true })).toHaveCount(0);
    expect(kinds).toEqual(["function"]);
    expect(stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup")).toHaveLength(1);
  });

  test("the tree marks the table or the function that is shown when they share a name", async ({ page }) => {
    const WS = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
    const fn = { ...OBJECT_ORDER, id: "fn_order", kind: "function", comment: "Order number of a row." };
    await open(page, `${ORDER_PAGE}?kind=function`, {
      [`${WS}/lookup`]: { json: { items: [{ id: "fn_order", kind: "function", full_name: "main.sales.order" }] } },
      [`${WS}/objects/fn_order`]: { json: fn },
      [`${WS}/schemas/sch_sales/objects`]: { json: { items: [OBJECT_ORDER, fn] } },
    });
    const rows = page.getByRole("tree").getByRole("treeitem", { level: 3 });
    await expect(rows).toHaveCount(2);
    await expect(rows.locator("a")).toHaveCount(2);
    await expect(rows.nth(0)).toHaveAttribute("data-href", ORDER_PAGE);
    await expect(rows.nth(1)).toHaveAttribute("data-href", `${ORDER_PAGE}?kind=function`);
    await expect(rows.nth(0)).toHaveAttribute("aria-selected", "false");
    await expect(rows.nth(1)).toHaveAttribute("aria-selected", "true");
  });

  test("a schema with nothing the person may see says only what is visible is listed", async ({ page }) => {
    await open(page, "/w/acme/catalog/main/ops", lookupOf("sch_ops", "schema", "main.ops"));
    await expect(page.getByText("No objects you can see")).toBeVisible();
  });
});
