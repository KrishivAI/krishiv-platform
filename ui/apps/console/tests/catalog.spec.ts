// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The catalog pages of platform 0.2: the journey steps of
// data in, and recover and copy, that run in the console, and the spec's page tests. Draft: Recently
// deleted runs against stubs of the catalog API's draft routes (api/openapi.stub.json); every other test
// is `fixme` and names the step it will check, so the list is the bundle's test plan.
import { expect, test, type Page } from "@playwright/test";
import { COMPUTES, NOW, OBJECT_ORDER, stubApi, type Overrides } from "./stubs";

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

const DAY = 86_400_000;
const at = (offsetDays: number) => new Date(Date.parse(NOW) + offsetDays * DAY).toISOString();

const DROPPED = {
  retention_days: 7,
  items: [
    {
      id: "sch_sales",
      kind: "schema",
      name: "main.sales",
      dropped_at: at(-1),
      dropped_by: "usr_asha",
      dropped_by_name: "Asha Rao",
      purge_after: at(6),
      within: null,
      children: 1,
      grants: 3,
      name_taken: false,
    },
    {
      id: "tbl_orders",
      kind: "table",
      name: "main.sales.orders",
      dropped_at: at(-1),
      dropped_by: "usr_asha",
      dropped_by_name: "Asha Rao",
      purge_after: at(6),
      within: "sch_sales",
      children: 0,
      grants: 1,
      name_taken: false,
    },
    {
      id: "tbl_tmp",
      kind: "table",
      name: "main.scratch.tmp",
      dropped_at: at(-3),
      dropped_by: null,
      dropped_by_name: null,
      purge_after: at(4),
      within: null,
      children: 0,
      grants: 0,
      name_taken: true,
    },
  ],
};

const undropped = (id: string, kind: string, full_name: string, restored_children = 0, expired_children = 0) => ({
  id,
  kind,
  full_name,
  restored_children,
  expired_children,
  grants: 3,
  version: 4,
});

const refusal = (status: number, code: string) => ({
  status,
  json: { error: { code, message: code, support_id: `stub-${status}` } },
});

const row = (page: Page, name: string) =>
  page.getByRole("list", { name: "Recently deleted" }).getByRole("listitem").filter({ hasText: name }).first();

test.describe("recover a dropped schema", () => {
  test("find it in Recently deleted: the schema with its table under it, days left", async ({ page }) => {
    await open(page, "/w/acme/catalog/~deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
    });
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Recently deleted");
    await expect(page.getByText("stay here for 7 days")).toBeVisible();
    const rows = page.getByRole("list", { name: "Recently deleted" }).getByRole("listitem");
    await expect(rows).toHaveCount(2);
    await expect(rows.first()).toContainText("main.sales");
    await expect(rows.first()).toContainText("6 days left");
    await expect(rows.first()).toContainText("1 object with it");
    await expect(rows.first()).toContainText("by Asha Rao");
    await expect(rows.nth(1)).toContainText("main.scratch.tmp");
    await expect(rows.nth(1)).not.toContainText(" by ");
  });

  test("UNDROP the schema: one call by id, the tree and its grants come back", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/~deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/schemas/sch_sales:undrop": {
        json: undropped("sch_sales", "schema", "main.sales", 1),
      },
    });
    await row(page, "main.sales").getByRole("button", { name: "Undrop" }).click();
    await expect
      .poll(() => stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith(":undrop")).map((s) => s.path))
      .toEqual(["/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/schemas/sch_sales:undrop"]);
    const undropCall = stubs.sent.find((s) => s.path.endsWith(":undrop"));
    expect(undropCall?.request.postDataJSON()).toEqual({ as_name: null });
    expect(undropCall?.request.headers()["idempotency-key"]).toBeTruthy();
    const status = page.getByRole("status").filter({ hasText: "is back" });
    await expect(status).toContainText("main.sales is back with its grants and 1 object.");
    await expect(status.getByRole("link", { name: "Open it" })).toHaveAttribute("href", "/w/acme/catalog/main/sales");
  });

  test("children past their own period stay deleted, and the page says how many", async ({ page }) => {
    await open(page, "/w/acme/catalog/~deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/schemas/sch_sales:undrop": {
        json: undropped("sch_sales", "schema", "main.sales", 0, 2),
      },
    });
    await row(page, "main.sales").getByRole("button", { name: "Undrop" }).click();
    await expect(page.getByRole("status").filter({ hasText: "is back" })).toContainText(
      "2 objects dropped with it were past their keeping period and stay deleted.",
    );
  });

  test("UNDROP ... AS: a reused name opens the new-name dialog, which sends as_name", async ({ page }) => {
    await open(page, "/w/acme/catalog/~deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:undrop": refusal(409, "conflict"),
    });
    await row(page, "main.scratch.tmp").getByRole("button", { name: "Undrop" }).click();
    const dialog = page.getByRole("dialog", { name: "Undrop under a new name" });
    await expect(dialog).toBeVisible();
    await expect(dialog).toContainText("Something else is called main.scratch.tmp now.");
    const field = dialog.getByLabel("New name");
    await expect(field).toHaveValue("tmp");
    // The old name or an empty one cannot be sent.
    await expect(dialog.getByRole("button", { name: "Undrop" })).toBeDisabled();
    await field.fill("");
    await expect(dialog.getByRole("button", { name: "Undrop" })).toBeDisabled();

    const asked: unknown[] = [];
    await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:undrop", async (route) => {
      asked.push(route.request().postDataJSON());
      await route.fulfill({ json: undropped("tbl_tmp", "table", "main.scratch.tmp_old") });
    });
    await field.fill("tmp_old");
    await dialog.getByRole("button", { name: "Undrop" }).click();
    await expect(dialog).toBeHidden();
    expect(asked).toEqual([{ as_name: "tmp_old" }]);
    await expect(page.getByRole("status").filter({ hasText: "is back" }).getByRole("link")).toHaveAttribute(
      "href",
      "/w/acme/catalog/main/scratch/tmp_old",
    );
  });

  test("the new-name dialog cancels without a second call", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/~deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:undrop": refusal(409, "conflict"),
    });
    await row(page, "main.scratch.tmp").getByRole("button", { name: "Undrop" }).click();
    const dialog = page.getByRole("dialog", { name: "Undrop under a new name" });
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(dialog).toBeHidden();
    expect(stubs.sent.filter((s) => s.path.endsWith(":undrop"))).toHaveLength(1);
    // Asking again opens it again.
    await row(page, "main.scratch.tmp").getByRole("button", { name: "Undrop" }).click();
    await expect(dialog).toBeVisible();
  });

  test("past purge_after: a 404 says it can no longer come back and reads the list again", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/~deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:undrop": refusal(404, "not_found"),
    });
    const reads = () => stubs.sent.filter((s) => s.method === "GET" && s.path.endsWith("/dropped")).length;
    const before = reads();
    await row(page, "main.scratch.tmp").getByRole("button", { name: "Undrop" }).click();
    await expect(row(page, "main.scratch.tmp").getByRole("alert")).toHaveText(
      "Past its keeping period: it can no longer come back.",
    );
    await expect.poll(reads).toBeGreaterThan(before);
  });

  test("a table whose schema is still deleted says to undrop the schema first (409 not_ready)", async ({ page }) => {
    await open(page, "/w/acme/catalog/~deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:undrop": refusal(409, "not_ready"),
    });
    await row(page, "main.scratch.tmp").getByRole("button", { name: "Undrop" }).click();
    await expect(page.getByRole("dialog")).toBeHidden();
    await expect(row(page, "main.scratch.tmp").getByRole("alert")).toHaveText(
      "Its schema or catalog is still deleted. Undrop that first: this comes back with it.",
    );
  });

  test("a 403 (ownership changed since the list) says who can undrop", async ({ page }) => {
    await open(page, "/w/acme/catalog/~deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:undrop": refusal(403, "permission_denied"),
    });
    await row(page, "main.scratch.tmp").getByRole("button", { name: "Undrop" }).click();
    await expect(row(page, "main.scratch.tmp").getByRole("alert")).toHaveText(
      "Only the owner or a workspace admin can undrop this.",
    );
  });

  test("PURGE one: Delete now asks first, then purges by id", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/~deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:purge": {},
    });
    await row(page, "main.scratch.tmp").getByRole("button", { name: "Delete now" }).click();
    const dialog = page.getByRole("dialog", { name: "Delete main.scratch.tmp for good?" });
    await expect(dialog).toContainText("It cannot be brought back");
    expect(stubs.sent.filter((s) => s.path.endsWith(":purge"))).toHaveLength(0);
    await dialog.getByRole("button", { name: "Delete for good" }).click();
    await expect(dialog).toBeHidden();
    expect(stubs.sent.filter((s) => s.path.endsWith(":purge")).map((s) => s.path)).toEqual([
      "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:purge",
    ]);
    await expect(page.getByRole("status").filter({ hasText: "for good" })).toHaveText(
      /main\.scratch\.tmp is deleted for good\./,
    );
  });

  test("a held purge (202) says the files take a while", async ({ page }) => {
    await open(page, "/w/acme/catalog/~deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/schemas/sch_sales:purge": { status: 202 },
    });
    await row(page, "main.sales").getByRole("button", { name: "Delete now" }).click();
    await page.getByRole("button", { name: "Delete for good" }).click();
    await expect(page.getByRole("status").filter({ hasText: "being deleted" })).toContainText(
      "main.sales is being deleted: its files take a while to go.",
    );
  });

  test("empty: says what the page is for", async ({ page }) => {
    await open(page, "/w/acme/catalog/~deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: { items: [] } },
    });
    await expect(page.getByText("Nothing deleted")).toBeVisible();
  });

  test.fixme("the undropped schema's table page lists its grants as before the drop", () => {});
  test.fixme("CLONE a table from the table page's statement", () => {});
  test.fixme("branch a table and discard the branch", () => {});
});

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
    const stubs = await open(page, "/w/acme/catalog/~deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
    });
    const kind = page.getByLabel("Kind");
    await expect(kind).toHaveValue("");
    await kind.selectOption({ label: "Tables" });
    await expect(page).toHaveURL(/\/catalog\/~deleted\?kind=table$/);
    await expect.poll(() => droppedCalls(stubs).at(-1)).toEqual({ kind: "table", within: null });
    // Back to all kinds: no filter in the address; the unfiltered list (already read) is shown again.
    await kind.selectOption({ label: "All kinds" });
    await expect(page).toHaveURL(/\/catalog\/~deleted$/);
    await expect(page.getByRole("list", { name: "Recently deleted" }).getByRole("listitem")).toHaveCount(2);
    expect(droppedCalls(stubs).every((c) => c.within === null)).toBe(true);
  });

  test("Show more brings the older drops, the ones nearest their purge", async ({ page }) => {
    const [first, ...rest] = DROPPED.items.filter((i) => !i.within);
    const older = { ...(rest[0] ?? first), id: "tbl_older", name: "main.raw.older" };
    await open(page, "/w/acme/catalog/~deleted");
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
    await open(page, "/w/acme/catalog/~deleted");
    const tokens: (string | null)[] = [];
    await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped?*", (route) => {
      const token = new URL(route.request().url()).searchParams.get("page_token");
      tokens.push(token);
      if (token === null) return route.fulfill({ json: { retention_days: 7, items: [first], next_page_token: "p2" } });
      // A 4xx: the client does not retry it by itself.
      if (tokens.filter((t) => t === "p2").length === 1) {
        return route.fulfill({
          status: 410,
          json: { error: { code: "gone", message: "The page is no longer kept." } },
        });
      }
      return route.fulfill({ json: { retention_days: 7, items: [older] } });
    });
    await page.reload();
    const rows = page.getByRole("list", { name: "Recently deleted" }).getByRole("listitem");
    await page.getByRole("button", { name: "Show more" }).click();
    await expect(page.getByRole("alert")).toBeVisible();
    await expect(rows).toHaveCount(1);
    await page.getByRole("alert").getByRole("button").click();
    await expect(rows).toHaveCount(2);
    await expect(page.getByRole("alert")).toHaveCount(0);
    expect(tokens).toEqual([null, "p2", "p2"]);
  });

  test("an unknown kind in the address is ignored", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/~deleted?kind=tables", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
    });
    await expect(page.getByLabel("Kind")).toHaveValue("");
    expect(droppedCalls(stubs)).toEqual([{ kind: null, within: null }]);
  });

  test("a dropped schema's tree on its own: 'with it' opens ?within=, Show everything leaves it", async ({ page }) => {
    await open(page, "/w/acme/catalog/~deleted", {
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
    await expect(page).toHaveURL(/\/catalog\/~deleted$/);
    await expect(rows).toHaveCount(2);
  });

  test("a name the rows are not under is not shown: the line says one catalog or schema", async ({ page }) => {
    await open(page, "/w/acme/catalog/~deleted?within=sch_sales&name=prod.finance", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: ORDERS_ONLY },
    });
    await expect(page.getByText("Only what was dropped inside one catalog or schema.")).toBeVisible();
    await expect(page.getByText("prod.finance")).toHaveCount(0);
  });

  test("nothing matches: says so and offers everything", async ({ page }) => {
    await open(page, "/w/acme/catalog/~deleted?kind=volume", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: { retention_days: 7, items: [] } },
    });
    await expect(page.getByText("Nothing deleted matches")).toBeVisible();
    await expect(page.getByRole("link", { name: "Show everything" }).first()).toHaveAttribute(
      "href",
      "/w/acme/catalog/~deleted",
    );
  });
});

test.describe("Catalog explorer and object pages", () => {
  const ORDER_PAGE = "/w/acme/catalog/main/sales/order";
  const LOOKUP = {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": {
      json: { id: "tbl_order", kind: "table", full_name: "main.sales.order" },
    },
  };
  const COMMITS = {
    items: [
      {
        id: 12,
        snapshot_id: "9223372036854775001",
        committed_at: at(-1),
        committed_by: "usr_asha",
        operation: "overwrite",
        restore_statement: "RESTORE TABLE main.sales.order TO VERSION AS OF 9223372036854775001",
      },
      {
        id: 11,
        snapshot_id: null,
        committed_at: at(-2),
        committed_by: "sp_platform",
        operation: null,
        restore_statement: null,
      },
    ],
  };

  test("an address with names reads the lookup once, then the object by id", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, LOOKUP);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("main.sales.order");
    await expect(page.getByText("One row per order.")).toBeVisible();
    const lookups = stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup");
    expect(lookups.map((s) => new URL(s.request.url()).searchParams.get("name"))).toEqual(["main.sales.order"]);
    expect(
      stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_order"),
    ).toHaveLength(1);
    await expect(page.getByRole("tab")).toHaveText(["Columns", "Sample", "Details", "History", "Grants"]);
  });

  test("Columns: name, type, comment, nulls; a masked column says 'masked for you' and never shows values", async ({
    page,
  }) => {
    const masked = { name: "email", type: "string", nullable: true, comment: null, masked: true };
    await open(page, ORDER_PAGE, {
      ...LOOKUP,
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_order": {
        json: { ...OBJECT_ORDER, columns: [...OBJECT_ORDER.columns, masked] },
      },
    });
    const rows = page.getByRole("tabpanel").getByRole("row");
    await expect(rows).toHaveCount(4);
    await expect(rows.nth(1)).toContainText("order_id");
    await expect(rows.nth(1)).toContainText("bigint");
    await expect(rows.nth(1)).toContainText("not null");
    await expect(rows.nth(1)).toContainText("The order's key.");
    await expect(rows.nth(2)).toContainText("allowed");
    await expect(rows.nth(3)).toContainText("emailmasked for you");
  });

  test("Details: the table's own fields, format first, a size in byte units", async ({ page }) => {
    await open(page, `${ORDER_PAGE}?tab=details`, LOOKUP);
    await expect(page.getByRole("tab", { name: "Details" })).toHaveAttribute("aria-selected", "true");
    const panel = page.getByRole("tabpanel");
    await expect(panel.locator("dt")).toHaveText(["format", "managed", "location", "size_bytes"]);
    await expect(panel.locator("dd").first()).toHaveText("iceberg");
    await expect(panel.locator("dd").nth(3)).toContainText("2.4 MiB");
  });

  test("History: commits newest first; restore shows the format's statement before it runs", async ({
    page,
    context,
  }) => {
    await context.grantPermissions(["clipboard-read", "clipboard-write"]);
    const stubs = await open(page, ORDER_PAGE, {
      ...LOOKUP,
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/tables/tbl_order/commits": { json: COMMITS },
    });
    await page.getByRole("tab", { name: "History" }).click();
    await expect(page).toHaveURL(/\?tab=history$/);
    const items = page.getByRole("list", { name: "History" }).getByRole("listitem");
    await expect(items).toHaveCount(2);
    await expect(items.first()).toContainText("overwrite by usr_asha");
    await expect(items.first()).toContainText("Snapshot 9223372036854775001");
    await expect(items.nth(1)).toContainText("No snapshot");
    await expect(items.nth(1).getByRole("button")).toHaveCount(0);
    await items.first().getByRole("button", { name: "Restore…" }).click();
    const dialog = page.getByRole("dialog", { name: "Restore main.sales.order to snapshot 9223372036854775001" });
    await expect(dialog).toContainText("RESTORE TABLE main.sales.order TO VERSION AS OF 9223372036854775001");
    await dialog.getByRole("button", { name: "Copy statement" }).click();
    await expect(page.getByRole("status").filter({ hasText: "Statement copied." })).toBeVisible();
    expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(
      "RESTORE TABLE main.sales.order TO VERSION AS OF 9223372036854775001",
    );
    // The console runs nothing itself.
    expect(stubs.sent.filter((s) => s.method !== "GET")).toEqual([]);
  });

  test("comment: PATCH with If-Match on the version shown", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, {
      ...LOOKUP,
      "PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_order": {
        json: { ...OBJECT_ORDER, comment: "Orders, one row each.", version: 2 },
      },
    });
    await page.getByRole("button", { name: "Edit comment" }).click();
    await page.getByLabel("Comment").fill("Orders, one row each.");
    await page.getByRole("button", { name: "Save" }).click();
    await expect(page.getByRole("status").filter({ hasText: "Comment saved." })).toBeVisible();
    await expect(page.getByText("Orders, one row each.")).toBeVisible();
    const patch = stubs.sent.find((s) => s.method === "PATCH");
    expect(patch?.request.headers()["if-match"]).toBe('"1"');
    expect(patch?.request.postDataJSON()).toEqual({ comment: "Orders, one row each." });
  });

  test("comment: a 412 shows 'Changed since you opened it' and Reload reads the object again", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, {
      ...LOOKUP,
      "PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_order": refusal(412, "conflict"),
    });
    await page.getByRole("button", { name: "Edit comment" }).click();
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
    await page.getByRole("button", { name: "Edit comment" }).click();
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

  test("a name with a slash is one part of the address", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/main/sales/in%2Fout", LOOKUP);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("main.sales.order");
    const asked = stubs.sent.find((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup");
    expect(new URL(asked?.request.url() ?? "").searchParams.get("name")).toBe("main.sales.`in/out`");
  });

  test("a name nobody can see is 'Not found, or not visible to you'", async ({ page }) => {
    await open(page, "/w/acme/catalog/main/sales/secret", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": refusal(404, "not_found"),
    });
    await expect(page.getByText("Not found, or not visible to you")).toBeVisible();
  });

  const lookupOf = (id: string, kind: string, full_name: string) => ({
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": { json: { id, kind, full_name } },
  });

  test("the explorer lists the catalogs the person may use, each a link, and links Recently deleted", async ({
    page,
  }) => {
    await open(page, "/w/acme/catalog");
    const list = page.getByRole("list", { name: "Catalogs" });
    await expect(list.getByRole("link")).toHaveText(["main", "samples"]);
    await expect(list.getByRole("link", { name: "main" })).toHaveAttribute("href", "/w/acme/catalog/main");
    await expect(list.getByText("The workspace's own tables.")).toBeVisible();
    await expect(page.getByRole("link", { name: "Recently deleted" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/~deleted",
    );
  });

  test("find a table by name: Go to reads GET …/lookup once and opens the name it resolved to", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog", LOOKUP);
    await page.getByLabel("Go to").fill("main.sales.order");
    await page.getByRole("button", { name: "Open" }).click();
    await expect(page).toHaveURL("/w/acme/catalog/main/sales/order");
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("main.sales.order");
    await expect(page.getByText("One row per order.")).toBeVisible();
    expect(stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup")).toHaveLength(1);
  });

  test("Go to a name nobody can see says so and stays on the explorer", async ({ page }) => {
    await open(page, "/w/acme/catalog", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": refusal(404, "not_found"),
    });
    await page.getByLabel("Go to").fill("main.secret.t");
    await page.getByRole("button", { name: "Open" }).click();
    await expect(page.getByRole("alert")).toHaveText("No main.secret.t, or it is not visible to you.");
    await expect(page).toHaveURL("/w/acme/catalog");
  });

  test("a catalog page: owner and comment, its schemas as links below it", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/main", lookupOf("cat_main", "catalog", "main"));
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("main");
    await expect(page.getByText("catalog · owner usr_asha")).toBeVisible();
    await expect(page.getByText("The workspace's own tables.")).toBeVisible();
    const list = page.getByRole("list", { name: "Schemas" });
    await expect(list.getByRole("link")).toHaveText(["sales", "ops"]);
    await expect(list.getByRole("link", { name: "sales" })).toHaveAttribute("href", "/w/acme/catalog/main/sales");
    expect(
      stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/catalogs/cat_main"),
    ).toHaveLength(1);
  });

  test("a schema page lists its objects with their kind; a name with a space is one encoded part", async ({ page }) => {
    await open(page, "/w/acme/catalog/main/sales", lookupOf("sch_sales", "schema", "main.sales"));
    const list = page.getByRole("list", { name: "Objects" });
    await expect(list.getByRole("link")).toHaveText(["order", "daily totals", "tax"]);
    await expect(list.getByRole("listitem").filter({ hasText: "daily totals" })).toContainText("view");
    await expect(list.getByRole("link", { name: "daily totals" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/main/sales/daily%20totals",
    );
    await expect(page.getByRole("link", { name: "Recently deleted here" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/~deleted?within=sch_sales&name=main.sales",
    );
  });

  test("a schema with nothing the person may see says only what is visible is listed", async ({ page }) => {
    await open(page, "/w/acme/catalog/main/ops", lookupOf("sch_ops", "schema", "main.ops"));
    await expect(page.getByText("No objects you can see")).toBeVisible();
  });

  const RUN = { id: "st-9", state: "running", compute: "default", submitted_at: NOW };
  const SAMPLE = {
    ...LOOKUP,
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements:estimate": {
      json: { estimate: { bytes: 2_400_000, files: 3 } },
    },
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements": { json: RUN },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-9": {
      json: { ...RUN, state: "succeeded", row_count: 2, credits: 0.0123 },
    },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-9/result": {
      json: {
        columns: [
          { name: "order_id", type: "bigint" },
          { name: "note", type: "string" },
        ],
        rows: [
          ["9223372036854775807", "first"],
          ["2", null],
        ],
      },
    },
  };
  const sampleTab = (page: Page) => page.getByRole("tab", { name: "Sample" }).click();

  test("Sample: the cost comes first; nothing runs until asked, then LIMIT 100 on the person's compute", async ({
    page,
  }) => {
    const stubs = await open(page, ORDER_PAGE, SAMPLE);
    await sampleTab(page);
    const panel = page.getByRole("tabpanel");
    await expect(panel.getByText("SELECT * FROM main.sales.`order` LIMIT 100")).toBeVisible();
    await expect(panel.getByText("Reads about 2.3 MiB from 3 files on default.")).toBeVisible();
    expect(stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements")).toHaveLength(0);
    await panel.getByRole("button", { name: "Run sample" }).click();
    const grid = panel.getByRole("table", { name: "Sample" });
    await expect(grid.getByRole("row")).toHaveCount(3);
    await expect(grid.getByRole("row").nth(1)).toContainText("9223372036854775807");
    await expect(grid.getByRole("row").nth(2)).toContainText("NULL");
    await expect(panel.getByText("2 rows · 0.012 credits")).toBeVisible();
    const runs = stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements");
    expect(runs.map((s) => s.request.postDataJSON() as unknown)).toEqual([
      { text: "SELECT * FROM main.sales.`order` LIMIT 100", compute: "default", wait_timeout: 0 },
    ]);
  });

  test("Sample: a stopped compute is not estimated; the button says it starts it first", async ({ page }) => {
    const stopped = COMPUTES.items.filter((c) => c.name === "default").map((c) => ({ ...c, state: "stopped" }));
    const stubs = await open(page, ORDER_PAGE, {
      ...SAMPLE,
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes": { json: { items: stopped } },
    });
    await sampleTab(page);
    const panel = page.getByRole("tabpanel");
    await expect(
      panel.getByText("default is stopped. Sampling starts it first, and it is billed while it runs."),
    ).toBeVisible();
    await expect(panel.getByRole("button", { name: "Start default and sample" })).toBeVisible();
    expect(
      stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements:estimate"),
    ).toHaveLength(0);
  });

  test("Sample: a failed run shows the engine's sentence", async ({ page }) => {
    await open(page, ORDER_PAGE, {
      ...SAMPLE,
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-9": {
        json: {
          ...RUN,
          state: "failed",
          error: {
            class: "TABLE_OR_VIEW_NOT_FOUND",
            sqlstate: "42P01",
            message: "The table main.sales.order cannot be found.",
          },
        },
      },
    });
    await sampleTab(page);
    await page.getByRole("button", { name: "Run sample" }).click();
    await expect(page.getByRole("alert")).toHaveText("The table main.sales.order cannot be found.");
  });
  test.fixme("Details: snapshots and the time-travel period once the catalog API names their fields", () => {});
  test.fixme("Grants: grant READ to a team; a viewer sees no Grants actions", () => {});
  test.fixme("schema and catalog pages: grants and storage ", () => {});
});

test.describe("data in", () => {
  // A volume's Files tab on the files API's draft shapes.
  const VOLUME_PAGE = "/w/acme/catalog/main/raw/landing";
  const VOL = "vol_landing";
  const FILES_API = `/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/volumes/${VOL}/files`;
  const uuid = (n: number) => `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`;
  const entry = (path: string, size: number) => ({
    path,
    file_id: `fil_${path.length}`,
    size,
    version: uuid(100 + path.length),
    modified_at: "2026-12-11T09:00:00Z",
    modified_by: { kind: "user", id: "usr_ana", name: "Ana" },
  });
  // One level a listing (`delimiter=/`) answers, by prefix.
  const LEVELS: Record<string, { files: ReturnType<typeof entry>[]; folders?: string[] }> = {
    "": { files: [entry("readme.txt", 5)], folders: ["incoming/"] },
    "incoming/": { files: [entry("incoming/a.csv", 2048)], folders: ["incoming/2026/"] },
  };
  // The object store's public address (playwright.config.ts puts its origin in `connect-src`).
  const STORE = "http://store.test:9000";
  const ABC_SHA = "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=";
  const VOLUME = {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": {
      json: { id: VOL, kind: "volume", full_name: "main.raw.landing" },
    },
    [`GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/${VOL}`]: {
      json: {
        ...OBJECT_ORDER,
        id: VOL,
        kind: "volume",
        name: "landing",
        full_name: "main.raw.landing",
        comment: null,
        details: { managed: true },
        columns: [],
      },
    },
    [`GET ${FILES_API}`]: { json: LEVELS[""] },
    [`POST ${FILES_API}:upload`]: {
      status: 201,
      json: {
        handle: "fwh_1",
        file_id: "fil_2",
        expires_at: "2026-12-13T08:00:00Z",
        parts: [
          {
            number: 1,
            url: `${STORE}/lake/vol_landing/incoming/abc.txt?partNumber=1&X-Amz-Signature=abc`,
            headers: [
              ["content-length", "3"],
              ["x-amz-checksum-sha256", ABC_SHA],
            ],
          },
        ],
      },
    },
    [`POST ${FILES_API}:complete`]: { json: entry("incoming/abc.txt", 3) },
    [`POST ${FILES_API}:abort`]: { status: 204 },
  };
  type PartPut = { headers: Record<string, string>; body: string };
  /** The store: each part `PUT` answered with the next status (200 past the list) and an `ETag` its CORS rules expose
   * (`exposeEtag: false`: one the page cannot read); its preflight allowed. */
  async function store(page: Page, statuses: number[], { exposeEtag = true } = {}) {
    const puts: PartPut[] = [];
    await page.route(`${STORE}/**`, async (route) => {
      const r = route.request();
      const cors = {
        "access-control-allow-origin": (await r.headerValue("origin")) ?? "*",
        "access-control-allow-methods": "PUT",
        "access-control-allow-headers": "x-amz-checksum-sha256",
        ...(exposeEtag ? { "access-control-expose-headers": "ETag" } : {}),
      };
      if (r.method() === "OPTIONS") return route.fulfill({ status: 204, headers: cors });
      puts.push({ headers: await r.allHeaders(), body: r.postData() ?? "" });
      return route.fulfill({
        status: statuses[puts.length - 1] ?? 200,
        headers: { ...cors, etag: `"e${puts.length}"` },
      });
    });
    return puts;
  }
  async function openVolume(page: Page, overrides: Overrides = VOLUME) {
    const url = test.info().project.use.baseURL ?? "http://127.0.0.1:4173";
    await page.context().addCookies([{ name: "krishiv_session", value: "s1", url }]);
    await page.clock.setFixedTime(new Date(NOW));
    const stubs = await stubApi(page, overrides);
    const listed: URLSearchParams[] = [];
    // After stubApi, so this route answers the listing first.
    await page.route(
      (u) => u.pathname === FILES_API,
      (route) => {
        const query = new URL(route.request().url()).searchParams;
        listed.push(query);
        return route.fulfill({ json: LEVELS[query.get("prefix") ?? ""] ?? { files: [] } });
      },
    );
    await page.goto(VOLUME_PAGE);
    await stubs.settled();
    return Object.assign(stubs, { listed });
  }
  const sentTo = (stubs: Awaited<ReturnType<typeof open>>, path: string) =>
    stubs.sent.filter((s) => s.method === "POST" && s.path === path).map((s) => s.request);

  test("a volume opens on Files: one level, the server's folders, then its files; a folder opens in the address", async ({
    page,
  }) => {
    const stubs = await openVolume(page);
    await expect(page.getByRole("tab")).toHaveText(["Files", "Details", "Grants"]);
    const rows = page.getByRole("table", { name: "Files" }).getByRole("row");
    await expect(rows).toHaveCount(3);
    await expect(rows.nth(1)).toContainText("incoming/");
    await expect(rows.nth(2)).toContainText("readme.txt");
    await page.getByRole("button", { name: "incoming/" }).click();
    await expect(page).toHaveURL(/\?prefix=incoming%2F$/);
    await expect(rows).toHaveCount(3);
    await expect(rows.nth(1)).toContainText("2026/");
    await expect(rows.nth(2)).toContainText("a.csv");
    await expect(rows.nth(2)).toContainText("2 KiB");
    await expect(page.getByText("Uploads go to incoming/")).toBeVisible();
    expect(stubs.listed.map((q) => [q.get("prefix"), q.get("delimiter")])).toEqual([
      [null, "/"],
      ["incoming/", "/"],
    ]);
  });

  test("upload a file to a volume: one PUT a part to the store with no cookie, then :complete with its ETag", async ({
    page,
  }) => {
    const puts = await store(page, [200]);
    const stubs = await openVolume(page);
    await page.getByRole("button", { name: "incoming/" }).click();
    await page
      .getByLabel("Upload files")
      .setInputFiles({ name: "abc.txt", mimeType: "text/plain", buffer: Buffer.from("abc") });
    const uploads = page.getByRole("list", { name: "Uploads" });
    await expect(uploads.getByRole("status")).toHaveText("Uploaded");
    const [start] = sentTo(stubs, `${FILES_API}:upload`);
    expect(start?.postDataJSON()).toEqual({
      path: "incoming/abc.txt",
      size: 3,
      parts: [{ number: 1, size: 3, sha256: ABC_SHA }],
    });
    expect(start?.headers()["idempotency-key"]).toBeTruthy();
    expect(puts).toHaveLength(1);
    expect(puts[0]?.body).toBe("abc");
    expect(puts[0]?.headers["x-amz-checksum-sha256"]).toBe(ABC_SHA);
    expect(puts[0]?.headers["cookie"]).toBeUndefined();
    expect(puts[0]?.headers["x-krishiv-csrf"]).toBeUndefined();
    const complete = sentTo(stubs, `${FILES_API}:complete`);
    expect(complete.map((r) => r.postDataJSON())).toEqual([{ handle: "fwh_1", parts: [{ number: 1, etag: '"e1"' }] }]);
    expect(complete[0]?.headers()["idempotency-key"]).toBeTruthy();
    expect(sentTo(stubs, `${FILES_API}:abort`)).toHaveLength(0);
  });

  test("uploads of two choices run one at a time, and one that ends while another folder is open shows in its own", async ({
    page,
  }) => {
    const puts = await store(page, [200, 200]);
    let release = () => {};
    const held = new Promise<void>((done) => (release = done));
    await page.route(`${STORE}/**`, async (route) => {
      await held;
      await route.fallback();
    });
    const stubs = await openVolume(page);
    const choose = (name: string) =>
      page.getByLabel("Upload files").setInputFiles({ name, mimeType: "text/plain", buffer: Buffer.from("abc") });
    await page.getByRole("button", { name: "incoming/" }).click();
    await choose("one.txt");
    await choose("two.txt");
    const uploads = page.getByRole("list", { name: "Uploads" }).getByRole("listitem");
    await expect(uploads.filter({ hasText: "one.txt" })).toContainText("Uploading 0%");
    await expect(uploads.filter({ hasText: "two.txt" })).toContainText("Waiting");
    expect(sentTo(stubs, `${FILES_API}:upload`)).toHaveLength(1);
    await page.getByRole("button", { name: "landing", exact: true }).click();
    const folder = () => stubs.listed.filter((q) => q.get("prefix") === "incoming/").length;
    const before = folder();
    release();
    await expect(uploads.filter({ hasText: "Uploaded" })).toHaveCount(2);
    expect(puts).toHaveLength(2);
    await page.getByRole("button", { name: "incoming/" }).click();
    await expect.poll(folder).toBeGreaterThan(before);
  });

  test("a failed upload offers 'Upload again' and sends :abort", async ({ page }) => {
    const puts = await store(page, [503, 200]);
    const stubs = await openVolume(page);
    await page
      .getByLabel("Upload files")
      .setInputFiles({ name: "abc.txt", mimeType: "text/plain", buffer: Buffer.from("abc") });
    const uploads = page.getByRole("list", { name: "Uploads" });
    await expect(uploads.getByRole("alert")).toHaveText(
      "The upload stopped (status 503) before the file was stored. Nothing of it was kept.",
    );
    expect(sentTo(stubs, `${FILES_API}:abort`).map((r) => r.postDataJSON())).toEqual([{ handle: "fwh_1" }]);
    expect(sentTo(stubs, `${FILES_API}:complete`)).toHaveLength(0);
    await uploads.getByRole("button", { name: "Upload again" }).click();
    await expect(uploads.getByRole("status")).toHaveText("Uploaded");
    expect(puts).toHaveLength(2);
    expect(sentTo(stubs, `${FILES_API}:upload`)).toHaveLength(2);
    expect(sentTo(stubs, `${FILES_API}:complete`)).toHaveLength(1);
  });

  test("a part whose URL has ended is sent again to a new one from the open upload", async ({ page }) => {
    const puts = await store(page, [403, 200]);
    const opened = `${FILES_API.replace(/files$/, "uploads")}/fwh_1`;
    const stubs = await openVolume(page, {
      ...VOLUME,
      [`GET ${opened}`]: {
        json: {
          handle: "fwh_1",
          file_id: "fil_2",
          path: "abc.txt",
          expires_at: "2026-12-13T08:00:00Z",
          parts: [{ number: 1, size: 3, sha256: ABC_SHA }],
          stored: [],
          missing: [
            {
              number: 1,
              url: `${STORE}/lake/abc.txt?X-Amz-Signature=new`,
              headers: [["x-amz-checksum-sha256", ABC_SHA]],
            },
          ],
        },
      },
    });
    const again = page.waitForRequest((r) => r.method() === "PUT" && r.url().includes("X-Amz-Signature=new"));
    await page
      .getByLabel("Upload files")
      .setInputFiles({ name: "abc.txt", mimeType: "text/plain", buffer: Buffer.from("abc") });
    await again;
    await expect(page.getByRole("list", { name: "Uploads" }).getByRole("status")).toHaveText("Uploaded");
    expect(puts.map((p) => p.body)).toEqual(["abc", "abc"]);
    expect(sentTo(stubs, `${FILES_API}:upload`)).toHaveLength(1);
    expect(sentTo(stubs, `${FILES_API}:abort`)).toHaveLength(0);
  });

  test("a part left without an answer asks the open upload once, then stops the upload", async ({ page }) => {
    await page.route(`${STORE}/**`, (route) => route.abort("connectionreset"));
    const opened = `${FILES_API.replace(/files$/, "uploads")}/fwh_1`;
    const stubs = await openVolume(page, {
      ...VOLUME,
      [`GET ${opened}`]: {
        json: {
          handle: "fwh_1",
          file_id: "fil_2",
          path: "abc.txt",
          expires_at: "2026-12-13T08:00:00Z",
          parts: [{ number: 1, size: 3, sha256: ABC_SHA }],
          stored: [],
          missing: [{ number: 1, url: `${STORE}/lake/abc.txt?X-Amz-Signature=new`, headers: [] }],
        },
      },
    });
    const again = page.waitForRequest((r) => r.url().includes("X-Amz-Signature=new"));
    await page
      .getByLabel("Upload files")
      .setInputFiles({ name: "abc.txt", mimeType: "text/plain", buffer: Buffer.from("abc") });
    await again;
    await expect(page.getByRole("list", { name: "Uploads" }).getByRole("alert")).toBeVisible();
    expect(sentTo(stubs, `${FILES_API}:abort`)).toHaveLength(1);
    expect(sentTo(stubs, `${FILES_API}:complete`)).toHaveLength(0);
  });

  test("a part whose ETag the store's CORS rules hide stops the upload and sends :abort", async ({ page }) => {
    const puts = await store(page, [200], { exposeEtag: false });
    const stubs = await openVolume(page);
    await page
      .getByLabel("Upload files")
      .setInputFiles({ name: "abc.txt", mimeType: "text/plain", buffer: Buffer.from("abc") });
    await expect(page.getByRole("list", { name: "Uploads" }).getByRole("alert")).toHaveText(
      "The storage did not say which part it stored, so the upload stopped and nothing of it was kept. An administrator needs the storage's CORS rules to expose the ETag header.",
    );
    expect(puts).toHaveLength(1);
    expect(sentTo(stubs, `${FILES_API}:abort`).map((r) => r.postDataJSON())).toEqual([{ handle: "fwh_1" }]);
    expect(sentTo(stubs, `${FILES_API}:complete`)).toHaveLength(0);
  });

  test("a refused start shows the server's reason and sends nothing else", async ({ page }) => {
    const puts = await store(page, []);
    const stubs = await openVolume(page, {
      ...VOLUME,
      [`POST ${FILES_API}:upload`]: {
        status: 400,
        json: {
          error: {
            code: "KRISHIV_UPLOAD_PLAN_INVALID",
            message: "The parts do not add up to the size.",
            support_id: "stub-400",
          },
        },
      },
    });
    await page
      .getByLabel("Upload files")
      .setInputFiles({ name: "abc.txt", mimeType: "text/plain", buffer: Buffer.from("abc") });
    await expect(page.getByRole("list", { name: "Uploads" }).getByRole("alert")).toHaveText(
      "The parts do not add up to the size.",
    );
    expect(puts).toHaveLength(0);
    expect(sentTo(stubs, `${FILES_API}:abort`)).toHaveLength(0);
  });
  /** `read_file` answered with the next of `answers` (the last one again past the list); the paths asked for, as
   * sent (percent-encoded). */
  async function readFiles(page: Page, answers: { status?: number; json: unknown }[]) {
    const asked: string[] = [];
    await page.route(
      (u) => u.pathname.startsWith(`${FILES_API}/`),
      (route) => {
        asked.push(new URL(route.request().url()).pathname.slice(FILES_API.length + 1));
        const answer = answers[Math.min(asked.length, answers.length) - 1];
        return route.fulfill({ status: answer?.status ?? 200, json: answer?.json });
      },
    );
    return asked;
  }

  test("a file downloads from the store's link, asked for at the click with its path as one segment", async ({
    page,
  }) => {
    const url = `${STORE}/lake/vol_landing/incoming/a.csv?X-Amz-Signature=abc`;
    const downloads: string[] = [];
    await page.route(`${STORE}/**`, (route) => {
      downloads.push(route.request().url());
      return route.fulfill({
        body: "a,b\n",
        headers: { "content-disposition": 'attachment; filename="a.csv"', "content-type": "text/csv" },
      });
    });
    await openVolume(page);
    const asked = await readFiles(page, [{ json: { file: entry("incoming/a.csv", 2048), url } }]);
    await page.getByRole("button", { name: "incoming/" }).click();
    const download = page.waitForEvent("download");
    await page.getByRole("button", { name: "Download a.csv" }).click();
    expect((await download).suggestedFilename()).toBe("a.csv");
    expect(asked).toEqual(["incoming%2Fa.csv"]);
    expect(downloads).toEqual([url]);
    await expect(page).toHaveURL(/\?prefix=incoming%2F$/);
    await expect(page.getByRole("alert")).toHaveCount(0);
  });

  test("a folder store's 409 says to copy the file with the CLI; a link that is not http(s) is not followed", async ({
    page,
  }) => {
    await openVolume(page);
    await readFiles(page, [
      {
        status: 409,
        json: {
          error: {
            code: "not_ready",
            class: "KRISHIV_FILE_URL_UNAVAILABLE",
            message: "This volume's store has no download links.",
            support_id: "stub-409",
          },
        },
      },
      { json: { file: entry("readme.txt", 5), url: "javascript:alert(1)" } },
    ]);
    await page.getByRole("button", { name: "Download readme.txt" }).click();
    await expect(page.getByRole("alert")).toHaveText(
      "This volume's storage gives out no download links. Copy the file with krishiv fs cp.",
    );
    await page.getByRole("button", { name: "Download readme.txt" }).click();
    await expect(page.getByRole("alert")).toHaveText("The server gave a download address the console does not open.");
    await expect(page).toHaveURL(new RegExp(`${VOLUME_PAGE}$`));
  });
  test.fixme("preview: read_files(...) LIMIT 1000 with inferred types; '12 rows are not dates' is shown", () => {});
  test.fixme("create the table: the statement shown is the one sent, with an Idempotency-Key; ends on its page", () => {});
  test.fixme("external Postgres and metric views", () => {});
});

test.describe("Home and Usage", () => {
  test.fixme("Home: first run offers the sample query, upload a file, connect from a laptop (GET …/home)", () => {});
  test.fixme("Home: a returning person sees their last three items and failed runs", () => {});
  test.fixme("Usage: totals and groups by person, agent, job, compute, day from GET …/usage", () => {});
});

// The second part (governance, cost and admin pages): `fixme` until the API's shapes are there.
test.describe("governed access", () => {
  test.fixme("tag a column PII from the table page's Columns tab", () => {});
  test.fixme("a tag-based mask and a row filter: create, then the Columns tab says 'masked for you'", () => {});
  test.fixme("a time-bound grant: the Grants tab shows its end and drops it after", () => {});
  test.fixme("hidden means absent: an object without USE is not in the tree, the search or a 404 page", () => {});
});

test.describe("cost control", () => {
  test.fixme("a team budget with a webhook: set it, see spend against it, the fired alert listed", () => {});
  test.fixme("cost per team and per query_tag on the Usage page", () => {});
  test.fixme("admin H2 secrets, H3 compute policies (a size refused), H4 notifications, H6 system health", () => {});
});
