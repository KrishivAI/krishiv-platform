// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The catalog pages of platform 0.2: the journey steps of
// data in, and recover and copy, that run in the console, and the spec's page tests. Draft: Recently
// deleted runs against stubs of the catalog API's draft routes (api/openapi.stub.json); every other test
// is `fixme` and names the step it will check, so the list is the bundle's test plan.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page, type Request } from "@playwright/test";
import type { components } from "../src/lib/api/schema.gen";
import { TABLE_LOADS_SERVED } from "../src/lib/catalog/served";
import { NOT_LOADED, refuseNewChunks } from "./chunks";
import { HEALTH, TABLE_HEALTH, TABLE_HEALTH_API } from "./table-health";
import {
  CAPABILITIES,
  COMPUTES,
  GRANTS,
  METRIC_VIEW,
  METRIC_VIEW_PAGE,
  FUNCTION,
  FUNCTION_PAGE,
  FUNCTION_READ,
  VIEW,
  VIEW_PAGE,
  VIEW_READ,
  NOW,
  OBJECT_ORDER,
  searched,
  stubApi,
  TAGS,
  WS_MEMBERS,
  type Overrides,
} from "./stubs";
import { fitsEverywhere } from "./widths";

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
      parent_id: "cat_main",
      parent_dropped: false,
      within: null,
      children: 1,
      grants: 3,
      name_taken: false,
      purge_rows: 2,
      purge_bytes: 2048,
    },
    {
      id: "tbl_orders",
      kind: "table",
      name: "main.sales.orders",
      dropped_at: at(-1),
      dropped_by: "usr_asha",
      dropped_by_name: "Asha Rao",
      purge_after: at(6),
      parent_id: "sch_sales",
      parent_dropped: true,
      within: "sch_sales",
      children: 0,
      grants: 1,
      name_taken: false,
      purge_rows: 1,
      purge_bytes: 2048,
    },
    {
      id: "tbl_tmp",
      kind: "table",
      name: "main.scratch.tmp",
      dropped_at: at(-3),
      dropped_by: null,
      dropped_by_name: null,
      purge_after: at(4),
      parent_id: "sch_scratch",
      parent_dropped: false,
      within: null,
      children: 0,
      grants: 0,
      name_taken: true,
      purge_rows: 1,
      purge_bytes: 512,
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

const refusal = (status: number, code: string, errorClass?: string) => ({
  status,
  json: {
    error: { code, ...(errorClass ? { class: errorClass } : {}), message: code, support_id: `stub-${status}` },
  },
});

const row = (page: Page, name: string) =>
  page.getByRole("list", { name: "Recently deleted" }).getByRole("listitem").filter({ hasText: name }).first();

/** U6's axe rules on the page as it is shown. */
async function axe(page: Page) {
  const found = await new AxeBuilder({ page })
    .withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"])
    .analyze();
  expect(found.violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join(", ")}`)).toEqual([]);
}

/** The links that show an object's parts, one of them, the part shown, and the facts under the name. */
const tabs = (page: Page) => page.getByRole("navigation", { name: "Object pages" }).getByRole("link");
const tab = (page: Page, name: string) =>
  page.getByRole("navigation", { name: "Object pages" }).getByRole("link", { name });
const shownPart = (page: Page) => page.locator(".o-panel");
/** One action from the "…" menu of a file's or folder's row. */
async function rowAction(page: Page, name: string, action: string) {
  await page.getByRole("button", { name: `More actions: ${name}`, exact: true }).click();
  await page.getByRole("menuitem", { name: action, exact: true }).click();
}
const facts = (page: Page) => page.locator(".k-facts");
/** The value of one fact under the page's title. */
const factOf = (page: Page, label: string) =>
  facts(page)
    .first()
    .locator("div")
    .filter({ has: page.locator("dt", { hasText: label }) })
    .locator("dd");

test.describe("recover a dropped schema", () => {
  test("find it in Recently deleted: the schema with its table under it, days left", async ({ page }) => {
    await open(page, "/w/acme/catalog/__deleted", {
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
    const stubs = await open(page, "/w/acme/catalog/__deleted", {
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
    await open(page, "/w/acme/catalog/__deleted", {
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
    await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:undrop": refusal(409, "conflict"),
    });
    await row(page, "main.scratch.tmp").getByRole("button", { name: "Undrop" }).click();
    const dialog = page.getByRole("dialog", { name: "Undrop under a new name" });
    await fitsEverywhere(page, dialog, { modal: true });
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
    const stubs = await open(page, "/w/acme/catalog/__deleted", {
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
    const stubs = await open(page, "/w/acme/catalog/__deleted", {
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
    await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:undrop": refusal(409, "not_ready"),
    });
    await row(page, "main.scratch.tmp").getByRole("button", { name: "Undrop" }).click();
    await expect(page.getByRole("dialog")).toBeHidden();
    await expect(row(page, "main.scratch.tmp").getByRole("alert")).toHaveText(
      "Its schema or catalog is still deleted. Undrop that first.",
    );
  });

  test("a 403 (no create right in the parent) says who to ask", async ({ page }) => {
    await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:undrop": refusal(403, "permission_denied"),
    });
    await row(page, "main.scratch.tmp").getByRole("button", { name: "Undrop" }).click();
    await expect(row(page, "main.scratch.tmp").getByRole("alert")).toHaveText(
      "You may not create this in its schema or catalog. Ask its owner or a workspace admin.",
    );
  });

  const purged = (id: string, kind: string, purged_rows: number, purged_bytes: number) => ({
    status: 202,
    json: { id, kind, purged_rows, purged_bytes },
  });

  test("PURGE one: Delete now asks first with what goes, then purges by id", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:purge": purged("tbl_tmp", "table", 1, 512),
    });
    const reads = () => stubs.sent.filter((s) => s.method === "GET" && s.path.endsWith("/dropped")).length;
    const before = reads();
    await row(page, "main.scratch.tmp").getByRole("button", { name: "Delete now" }).click();
    const dialog = page.getByRole("dialog", { name: "Delete main.scratch.tmp for good?" });
    await fitsEverywhere(page, dialog, { modal: true });
    await expect(dialog).toContainText("This deletes 1 item for good. Its stored table data: 512 bytes.");
    await expect(dialog).toContainText("It cannot be brought back");
    expect(stubs.sent.filter((s) => s.path.endsWith(":purge"))).toHaveLength(0);
    await dialog.getByRole("button", { name: "Delete for good" }).click();
    await expect(dialog).toBeHidden();
    expect(stubs.sent.filter((s) => s.path.endsWith(":purge")).map((s) => s.path)).toEqual([
      "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:purge",
    ]);
    await expect(page.getByRole("status").filter({ hasText: "for good" })).toHaveText(
      /main\.scratch\.tmp is deleted for good\.\s*The storage it used \(512 bytes\) is freed in the background\./,
    );
    await expect.poll(reads).toBeGreaterThan(before);
  });

  test("a schema's purge counts everything in the trash under it", async ({ page }) => {
    await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/schemas/sch_sales:purge": purged("sch_sales", "schema", 2, 2048),
    });
    await row(page, "main.sales").getByRole("button", { name: "Delete now" }).click();
    const dialog = page.getByRole("dialog", { name: "Delete main.sales for good?" });
    await expect(dialog).toContainText("This deletes 2 items for good. Its stored table data: 2 KiB.");
    await expect(dialog).toContainText("neither can anything deleted from it, then or before");
    await dialog.getByRole("button", { name: "Delete for good" }).click();
    await expect(page.getByRole("status").filter({ hasText: "for good" })).toContainText(
      "main.sales is deleted for good: 2 items.",
    );
  });

  for (const [why, answer, text] of [
    [
      "409 past the safety stop",
      refusal(409, "conflict", "KRISHIV_PURGE_TOO_LARGE"),
      /^This is too much to delete at once/,
    ],
    ["403 for files", refusal(403, "permission_denied"), /^Only a workspace admin can delete this now/],
  ] as const) {
    test(`a refused purge (${why}) says why on the row, which stays`, async ({ page }) => {
      await open(page, "/w/acme/catalog/__deleted", {
        "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
        "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/schemas/sch_sales:purge": answer,
      });
      await row(page, "main.sales").getByRole("button", { name: "Delete now" }).click();
      await page.getByRole("button", { name: "Delete for good" }).click();
      await expect(page.getByRole("dialog")).toBeHidden();
      await expect(row(page, "main.sales").getByRole("alert")).toHaveText(text);
      await expect(page.getByRole("status").filter({ hasText: "for good" })).toHaveCount(0);
    });
  }

  test("a purge of a row no longer in the trash (404) says so and reads the list again", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:purge": refusal(404, "not_found"),
    });
    const reads = () => stubs.sent.filter((s) => s.method === "GET" && s.path.endsWith("/dropped")).length;
    const before = reads();
    await row(page, "main.scratch.tmp").getByRole("button", { name: "Delete now" }).click();
    await page.getByRole("button", { name: "Delete for good" }).click();
    await expect(page.getByRole("status").filter({ hasText: "no longer here" })).toContainText(
      "main.scratch.tmp is no longer here: it was deleted for good or brought back.",
    );
    await expect.poll(reads).toBeGreaterThan(before);
  });

  test("empty: says what the page is for", async ({ page }) => {
    await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: { items: [] } },
    });
    await expect(page.getByText("Nothing deleted")).toBeVisible();
  });

  test.fixme("the undropped schema's table page lists its grants as before the drop", () => {});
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

test.describe("Catalog explorer and object pages", () => {
  const ORDER_PAGE = "/w/acme/catalog/main/sales/order";
  const LOOKUP = {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": {
      json: { items: [{ id: "tbl_order", kind: "table", full_name: "main.sales.order" }] },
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

  const certified = (more: object) => ({
    ...LOOKUP,
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/certifications": {
      json: {
        items: [
          {
            id: "crt_1",
            object: "table/tbl_order",
            name: "main.sales.order",
            status: "certified",
            note: "Checked against the ledger every night.",
            certified_by: { kind: "user", id: "usr_asha", name: "Asha Rao" },
            certified_at: at(-24),
            ...more,
          },
        ],
      },
    },
  });

  test("a certified table says so beside its kind, and who certified it and why", async ({ page }) => {
    await open(page, ORDER_PAGE, certified({}));
    const main = page.getByRole("main");
    await expect(main.locator(".k-badge", { hasText: /^Certified$/ })).toBeVisible();
    await expect(main.locator(".k-callout--ok")).toContainText("Certified by Asha Rao on");
    await expect(main.locator(".k-callout--ok")).toContainText("Checked against the ledger every night.");
  });

  test("a table that changed after it was certified says that it did", async ({ page }) => {
    await open(page, ORDER_PAGE, certified({ changed_since: at(-2) }));
    const main = page.getByRole("main");
    await expect(main.locator(".k-badge", { hasText: "Certified, then changed" })).toBeVisible();
    await expect(main.locator(".k-callout--warn")).toContainText("It changed after that, on");
  });

  test("a deprecated table links to what to use in place of it", async ({ page }) => {
    await open(page, ORDER_PAGE, {
      ...certified({ status: "deprecated", note: "Replaced.", replacement: "table/tbl_order2" }),
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_order2": {
        json: { ...OBJECT_ORDER, id: "tbl_order2", name: "order2", full_name: "main.sales.order2" },
      },
    });
    const main = page.getByRole("main");
    await expect(main.locator(".k-badge", { hasText: /^Deprecated$/ })).toBeVisible();
    await expect(main.getByRole("link", { name: "main.sales.order2" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/main/sales/order2",
    );
  });

  test("a table without a certification, or one that cannot be read, says nothing of it", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, {
      ...LOOKUP,
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/certifications": refusal(403, "permission_denied"),
    });
    await expect(page.getByText("One row per order.")).toBeVisible();
    await expect.poll(() => stubs.sent.filter((s) => s.path.endsWith("/certifications")).length).toBeGreaterThan(0);
    await stubs.idle();
    await expect(page.getByRole("main")).not.toContainText(/Certified|Deprecated/);
  });

  const CERTIFY_API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/table/tbl_order/certification";
  /** The person may write the tag that certifying needs. */
  const mayCertify = {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/tags": {
      json: { items: [{ ...TAGS.items[0], id: "tag_cert", key: "krishiv.certification" }] },
    },
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain": { json: { allowed: true, chain: [] } },
  };
  const certifyMenu = async (page: Page) => {
    await page.getByRole("button", { name: "More actions: main.sales.order" }).click();
    return page.getByRole("menuitem", { name: "Certify or deprecate" });
  };

  test("a person who may certify deprecates a table and names what to use instead", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, {
      ...certified({}),
      ...mayCertify,
      [`PUT ${CERTIFY_API}`]: { json: { id: "crt_1", object: "table/tbl_order", status: "deprecated" } },
    });
    await stubs.idle();
    await (await certifyMenu(page)).click();
    const form = page.getByRole("dialog", { name: "Certify or deprecate" });
    await expect(form.getByLabel("Reason", { exact: true })).toHaveValue("Checked against the ledger every night.");
    await expect(form.getByLabel("Use instead")).toHaveCount(0);
    await form.getByLabel("Status").selectOption("deprecated");
    await form.getByLabel("Use instead").fill("main.sales.order");
    await form.getByLabel("Reason", { exact: true }).fill("Replaced.\nUse the new one.");
    await form.getByRole("button", { name: "Save" }).click();
    await expect(form.getByText("This is the one you are deprecating.")).toBeVisible();
    expect(stubs.sent.filter((s) => s.method === "PUT")).toEqual([]);
    await form.getByLabel("Use instead").fill("");
    await form.getByRole("button", { name: "Save" }).click();
    await expect(form).toBeHidden();
    await expect(page.getByRole("status").filter({ hasText: "Deprecated." })).toHaveCount(1);
    const puts = stubs.sent.filter((s) => s.method === "PUT");
    expect(puts.map((s) => s.path)).toEqual([CERTIFY_API]);
    expect(puts[0]?.request.postDataJSON()).toEqual({ status: "deprecated", note: "Replaced. Use the new one." });
  });

  test("the certify form fits every size, and Neither takes the mark off", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, {
      ...certified({}),
      ...mayCertify,
      [`DELETE ${CERTIFY_API}`]: { status: 204 },
    });
    await stubs.idle();
    await (await certifyMenu(page)).click();
    const form = page.getByRole("dialog", { name: "Certify or deprecate" });
    await form.getByLabel("Status").selectOption("deprecated");
    await fitsEverywhere(page, form, { modal: true });
    await form.getByLabel("Status").selectOption("none");
    await expect(form.getByLabel("Reason", { exact: true })).toHaveCount(0);
    await form.getByRole("button", { name: "Save" }).click();
    await expect(form).toBeHidden();
    expect(stubs.sent.filter((s) => s.method === "DELETE").map((s) => s.path)).toEqual([CERTIFY_API]);
  });

  test("a person who may not certify is not offered it", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, {
      ...certified({}),
      ...mayCertify,
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain": { json: { allowed: false, chain: [] } },
    });
    await stubs.idle();
    await expect(await certifyMenu(page)).toHaveCount(0);
    await expect(page.getByRole("menuitem", { name: "Copy name" })).toBeVisible();
  });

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
      "Permissions",
      "Details",
    ]);
  });

  test("Columns: name, type, comment, nulls; a masked column says 'masked for you' and never shows values", async ({
    page,
  }) => {
    const masked = { name: "email", type: "string", nullable: true, comment: null, masked: true };
    await open(page, `${ORDER_PAGE}?tab=columns`, {
      ...LOOKUP,
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_order": {
        json: { ...OBJECT_ORDER, columns: [...OBJECT_ORDER.columns, masked] },
      },
    });
    const rows = shownPart(page).getByRole("row");
    await expect(rows).toHaveCount(4);
    await expect(rows.nth(1)).toContainText("order_id");
    await expect(rows.nth(1)).toContainText("bigint");
    await expect(rows.nth(1)).toContainText("not null");
    await expect(rows.nth(1)).toContainText("The order's key.");
    await expect(rows.nth(2)).toContainText("allowed");
    await expect(rows.nth(3)).toContainText("emailmasked for you");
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
    await expect(panel.getByRole("row")).toHaveCount(15);
    await search.fill("postcode");
    await expect(panel.getByRole("row")).toHaveCount(2);
    await expect(panel.getByRole("row").nth(1)).toContainText("col_4");
    await search.fill("nothing like it");
    await expect(panel.getByRole("heading", { name: "No column matches" })).toBeVisible();
    await axe(page);
    await panel.getByRole("button", { name: "Clear the search" }).click();
    await expect(panel.getByRole("row")).toHaveCount(15);
    await fitsEverywhere(page, page.getByRole("main"));
  });

  test("Columns: a narrow table has no search", async ({ page }) => {
    await open(page, `${ORDER_PAGE}?tab=columns`, LOOKUP);
    await expect(shownPart(page).getByRole("row")).toHaveCount(3);
    await expect(shownPart(page).getByRole("searchbox")).toHaveCount(0);
  });

  test("Details: the table's own fields, format first, a size in byte units", async ({ page }) => {
    await open(page, `${ORDER_PAGE}?tab=details`, LOOKUP);
    await expect(tab(page, "Details")).toHaveAttribute("aria-current", "page");
    const panel = shownPart(page);
    await expect(panel.locator("dt")).toHaveText(["Format", "Managed", "Location", "Size", "Created", "Updated"]);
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
    await tab(page, "History").click();
    await expect(page).toHaveURL(/\?tab=history$/);
    const items = page.getByRole("table", { name: "History" }).locator("tbody tr");
    await expect(items).toHaveCount(2);
    await expect(items.first()).toContainText("overwrite by usr_asha");
    await expect(items.first()).toContainText("9223372036854775001");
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
    // The console runs nothing itself (whether the caller may share is a question asked with a POST).
    expect(stubs.sent.filter((s) => s.method !== "GET" && !s.path.endsWith("/access:explain"))).toEqual([]);
  });

  const TABLE_API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/tables/tbl_order";
  const stat = (id: number, over: object = {}) => ({
    id,
    committed_at: at(id - 13),
    snapshot_id: "9223372036854775001",
    inconsistent: false,
    moved: null,
    operation: "append",
    total_records: 1_200_000,
    added_records: 1_500,
    deleted_records: 1,
    total_position_deletes: 0,
    total_equality_deletes: 0,
    total_bytes: 2_516_582,
    ...over,
  });
  const historyWith = (stats: object) => ({
    ...LOOKUP,
    [`GET ${TABLE_API}/commits`]: { json: COMMITS },
    [`GET ${TABLE_API}/stats`]: stats,
  });

  test("History: when the data last changed, rows, size, the trend, and what each commit changed", async ({ page }) => {
    const items = [stat(12, { operation: "replace", added_records: 0, deleted_records: 0 }), stat(11)];
    await open(page, `${ORDER_PAGE}?tab=history`, historyWith({ json: { items } }));
    const facts = page.getByRole("region", { name: "Freshness and size" });
    await expect(facts.locator("dt")).toHaveText(["Last data change"]);
    // The compaction is newer and brought no data.
    const commits = page.getByRole("table", { name: "History" }).locator("tbody tr");
    const loaded = await commits.nth(1).locator("td").first().innerText();
    await expect(facts.locator("dd").first()).toHaveText(loaded);
    // How many rows and bytes there are now is above the tabs.
    await expect(factOf(page, "Rows")).toHaveText("1,200,000");
    await expect(factOf(page, "Size")).toHaveText("2.4 MiB");
    await expect(facts.locator(".db-plot svg")).toBeVisible();
    await expect(facts.getByText("A gap is a commit")).toHaveCount(0);
    await expect(commits.nth(1)).toContainText("1,500 rows written");
    await expect(commits.nth(1)).toContainText("1 row removed or rewritten");
    await expect(commits.first()).not.toContainText("rows");
  });

  test("History: a row count that is not known says why, and never shows the recorded total", async ({ page }) => {
    const items = [stat(12, { total_position_deletes: 4, total_bytes: null }), stat(11, { moved: "rollback" })];
    await open(page, `${ORDER_PAGE}?tab=history`, historyWith({ json: { items } }));
    const facts = page.getByRole("region", { name: "Freshness and size" });
    await expect(factOf(page, "Rows")).toHaveText("Unknown");
    await expect(factOf(page, "Size")).toHaveText("Unknown");
    await page.getByRole("button", { name: "Help: Rows" }).click();
    await expect(page.getByRole("dialog", { name: "Help: Rows" })).toContainText("Unknown: the table has delete files");
    await page.keyboard.press("Escape");
    await expect(facts.getByText("A gap is a commit whose row count is not known.")).toBeVisible();
    await expect(page.getByRole("row").filter({ hasText: "Rolled back to this snapshot" })).toHaveCount(1);
  });

  test("History: without the right to the numbers, the commits still list", async ({ page }) => {
    const error = { error: { code: "KRISHIV_FORBIDDEN", class: "forbidden", message: "READ is needed on the table" } };
    await open(page, `${ORDER_PAGE}?tab=history`, historyWith({ status: 403, json: error }));
    await expect(page.getByRole("region", { name: "Freshness and size" })).toContainText("READ is needed on the table");
    await expect(page.getByRole("table", { name: "History" }).locator("tbody tr")).toHaveCount(2);
  });

  test("History: a table with no statistics yet says when they start", async ({ page }) => {
    await open(page, `${ORDER_PAGE}?tab=history`, historyWith({ json: { items: [], next_page_token: null } }));
    await expect(page.getByText("They start with the next commit to the main branch.")).toBeVisible();
  });

  const healthWith = (over: object) => ({
    ...LOOKUP,
    ...TABLE_HEALTH,
    [TABLE_HEALTH_API]: { json: { ...HEALTH, ...over } },
  });

  test("Health: the grade in words, the score, and the reasons worst first with the unknown ones last", async ({
    page,
  }) => {
    await open(page, `${ORDER_PAGE}?tab=health`, healthWith({}));
    const health = page.getByRole("region", { name: "Table health" });
    await expect(health.locator("dd").first()).toHaveText(/^C\s+Fair$/);
    await expect(health.locator("dd").nth(1)).toHaveText("72 of 100");
    await expect(health.locator("dd").nth(2)).toContainText("2026");
    const rows = health.getByRole("table", { name: "Reasons" }).getByRole("row");
    await expect(rows).toHaveCount(4);
    await expect(rows.nth(1)).toContainText(/Small files.*Critical/);
    for (const figure of ["24,000 data files", "3,100 delete files", "46.9 GiB in all"])
      await expect(rows.nth(1)).toContainText(figure);
    await expect(rows.nth(2)).toContainText(/Delete files.*Warning/);
    await expect(rows.nth(3)).toContainText(/Orphan files.*Not known.*not measured yet/);
    await expect(health.getByText("A check that is not measured yet takes nothing off the score.")).toBeVisible();
    await expect(health.getByText("No problems found")).toHaveCount(0);
  });

  test("Health: the tab opens with the keyboard and keeps its address", async ({ page }) => {
    await open(page, `${ORDER_PAGE}?tab=history`, healthWith({}));
    await tab(page, "Health").focus();
    await page.keyboard.press("Enter");
    await expect(page).toHaveURL(/\?tab=health$/);
    await expect(page.getByRole("region", { name: "Table health" })).toContainText("72 of 100");
  });

  test("Health: without a grade it says when one appears, and lists what is known", async ({ page }) => {
    const checks = HEALTH.checks.map((c) =>
      ["small_files", "many_files", "delete_files"].includes(c.check)
        ? { ...c, level: "unknown", cause: "not_recorded" }
        : c.check === "snapshots"
          ? { ...c, level: "warning" }
          : c,
    );
    const none = { score: null, grade: null, data_files: null, delete_files: null, total_bytes: null };
    await open(page, `${ORDER_PAGE}?tab=health`, healthWith({ ...none, snapshots: 1_500, checks }));
    const health = page.getByRole("region", { name: "Table health" });
    await expect(health.locator("dd").first()).toContainText("The grade appears after the next commit.");
    await expect(health.getByText("of 100")).toHaveCount(0);
    await expect(health.getByRole("row").nth(1)).toContainText(/Snapshots.*Warning.*1,500 snapshots/);
    await expect(health.getByRole("row").nth(2)).toContainText(/Small files.*Not known/);
    await expect(health.getByText("No problems found")).toHaveCount(0);
  });

  test("Health: a manifest list that cannot be read leaves no grade, and the known figures stay", async ({ page }) => {
    const checks = HEALTH.checks.map((c) =>
      c.check === "manifests" ? { ...c, level: "unknown", cause: "unreadable" } : c,
    );
    await open(page, `${ORDER_PAGE}?tab=health`, healthWith({ score: null, grade: null, manifests: null, checks }));
    const health = page.getByRole("region", { name: "Table health" });
    await expect(health.locator("dd").first()).toContainText(/No grade yet.*could not be read/);
    await expect(health.getByRole("row").nth(1)).toContainText(/Small files.*Critical.*24,000 data files/);
    await expect(health.getByRole("row").nth(3)).toContainText(/Manifests.*Not known.*could not be read/);
    await expect(health.getByText("takes nothing off the score")).toHaveCount(0);
  });

  test("Health: a table with no commit yet has no problems and no date", async ({ page }) => {
    const checks = HEALTH.checks.map((c) =>
      c.check === "orphan_files" ? c : { check: c.check, level: "ok", cause: null },
    );
    const empty = { score: 100, grade: "A", snapshot_id: null, committed_at: null, data_files: 0, delete_files: 0 };
    await open(page, `${ORDER_PAGE}?tab=health`, healthWith({ ...empty, total_bytes: 0, checks }));
    const health = page.getByRole("region", { name: "Table health" });
    await expect(health.locator("dd").first()).toHaveText(/^A\s+Very good$/);
    await expect(health.locator("dd").nth(2)).toHaveText("No commit yet");
    await expect(health.getByText("No problems found")).toBeVisible();
    await expect(health.getByRole("row")).toHaveCount(2);
  });

  test("Health: a failed read says so and can be tried again", async ({ page }) => {
    const error = { error: { code: "KRISHIV_FORBIDDEN", class: "forbidden", message: "READ is needed on the table" } };
    await open(page, `${ORDER_PAGE}?tab=health`, { ...LOOKUP, [TABLE_HEALTH_API]: { status: 403, json: error } });
    const health = page.getByRole("region", { name: "Table health" });
    await expect(health).toContainText("READ is needed on the table");
    await expect(health.locator("dd")).toHaveCount(0);
    await page.route(`**${TABLE_HEALTH_API.slice("GET ".length)}`, (route) => route.fulfill({ json: HEALTH }));
    await health.getByRole("button", { name: "Try again" }).click();
    await expect(health).toContainText("72 of 100");
  });

  test("History: numbers older than the commits are read on their own, and a failed page can be retried", async ({
    page,
  }) => {
    const compaction = stat(12, { operation: "replace", added_records: 0, deleted_records: 0 });
    await open(
      page,
      `${ORDER_PAGE}?tab=history`,
      historyWith({ json: { items: [compaction], next_page_token: "s2" } }),
    );
    const facts = page.getByRole("region", { name: "Freshness and size" });
    await expect(facts.locator("dd").first()).toHaveText("None in the statistics read so far");
    // The commit without a row in the statistics is listed, with no counts.
    const second = page.getByRole("table", { name: "History" }).locator("tbody tr").nth(1);
    await expect(second).not.toContainText("rows");
    let fail = true;
    await page.route(`**${TABLE_API}/stats?*page_token=s2*`, (route) =>
      fail
        ? route.fulfill({
            status: 400,
            json: {
              error: { code: "invalid_request", message: "The page token has expired.", support_id: "stub-400" },
            },
          })
        : route.fulfill({ json: { items: [stat(11, { operation: "replace", added_records: 88 })] } }),
    );
    await facts.getByRole("button", { name: "Show older statistics" }).click();
    await expect(facts).toContainText("The page token has expired.");
    await expect(factOf(page, "Rows")).toHaveText("1,200,000");
    fail = false;
    await facts.getByRole("button", { name: "Try again" }).click();
    await expect(second).toContainText("88 rows written");
    await expect(facts.locator("dd").first()).toHaveText("None in the recorded statistics");
    await expect(facts.getByRole("button")).toHaveCount(0);
  });

  test("History: older commits bring their numbers with them", async ({ page }) => {
    await open(page, `${ORDER_PAGE}?tab=history`, historyWith({ json: { items: [stat(12)], next_page_token: "s2" } }));
    const [newest, oldest] = COMMITS.items;
    await page.route(`**${TABLE_API}/commits?*`, (route) =>
      route.fulfill({
        json: route.request().url().includes("page_token=c2")
          ? { items: [oldest] }
          : { items: [newest], next_page_token: "c2" },
      }),
    );
    await page.route(`**${TABLE_API}/stats?*page_token=s2*`, (route) =>
      route.fulfill({ json: { items: [stat(11, { added_records: 77 })] } }),
    );
    await page.reload();
    await page.getByRole("button", { name: "Show older commits" }).click();
    await expect(page.getByRole("row").filter({ hasText: "77 rows written" })).toHaveCount(1);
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

  const lookupOf = (id: string, kind: string, full_name: string) => ({
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": { json: { items: [{ id, kind, full_name }] } },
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
  const MAY_CREATE = {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
      json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, catalog: ["CREATE"] } },
    },
  };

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
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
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

  test("a table's head: the way back, its kind, Query with the table, and the rest in one menu", async ({ page }) => {
    await open(page, ORDER_PAGE, LOOKUP);
    const main = page.getByRole("main");
    await expect(main.locator(".k-crumbs").getByRole("link")).toHaveText(["Catalog", "main", "sales"]);
    await expect(main.locator(".k-badge").first()).toHaveText("Table");
    await expect(main.getByRole("link", { name: "Query", exact: true })).toHaveAttribute(
      "href",
      /^\/w\/acme\/sql\/?\?from=main\.sales\.order$/,
    );
    await page.getByRole("button", { name: "More actions: main.sales.order" }).click();
    await expect(page.getByRole("menuitem")).toHaveText(["Copy name"]);
    await axe(page);
  });

  test("a table the reader may see but not read has no Query button", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, {
      ...LOOKUP,
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain": { json: { allowed: false, chain: [] } },
    });
    await stubs.settled();
    await expect(page.getByRole("button", { name: "More actions: main.sales.order" })).toBeVisible();
    await expect(page.getByRole("link", { name: "Query", exact: true })).toHaveCount(0);
    await expect(factOf(page, "You can")).toHaveText("See it, not its data");
  });

  test("the facts say what the reader may do, and claim nothing when that cannot be read", async ({ page }) => {
    await open(page, ORDER_PAGE, LOOKUP);
    await expect(factOf(page, "You can")).toHaveText("Read the data");
    const failed = await open(page, ORDER_PAGE, {
      ...LOOKUP,
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain": { status: 500, json: {} },
    });
    await failed.settled();
    await expect(factOf(page, "Owner")).toBeVisible();
    await expect(factOf(page, "You can")).toHaveCount(0);
  });

  test("Overview: what it is, a sample that waits to be asked, and what it is connected to", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, LOOKUP);
    await expect(tab(page, "Overview")).toHaveAttribute("aria-current", "page");
    await expect(page.getByRole("region", { name: "About" })).toContainText("One row per order.");
    await expect(page.getByRole("region", { name: "Sample data" })).toBeVisible();
    const connected = page.getByRole("region", { name: "Connected" });
    await expect(connected.getByRole("link", { name: "main.sales" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/main/sales",
    );
    expect(stubs.sent.filter((s) => s.path.endsWith("/statements"))).toHaveLength(0);
    await connected.getByRole("link", { name: "Who has access" }).click();
    await expect(page).toHaveURL(/\?tab=grants$/);
    await expect(tab(page, "Permissions")).toHaveAttribute("aria-current", "page");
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
    // The refusal is told once, by the Permissions tab, which reads the same answer.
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

  const memberId = (name: string) => WS_MEMBERS.items.find((mb) => mb.name === name)?.id ?? name;
  const GRANTS_API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/grants";
  const EXPLAIN_API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain";
  const MANAGER = { [`POST ${EXPLAIN_API}`]: { json: { allowed: true, chain: [] } } };
  const sentAt = (stubs: Awaited<ReturnType<typeof open>>, method: string, path: string) =>
    stubs.sent.filter((s) => s.method === method && s.path === path);

  test("Grants: who holds which verb and where it comes from; a viewer sees no Grants actions", async ({ page }) => {
    const stubs = await open(page, `${ORDER_PAGE}?tab=grants`, { ...LOOKUP, [`GET ${GRANTS_API}`]: { json: GRANTS } });
    const rows = page.getByRole("region", { name: "Grants on table tbl_order" }).getByRole("row");
    await expect(rows).toHaveCount(4);
    await expect(rows.nth(1).getByRole("cell")).toHaveText([
      "data-eng",
      "WRITE",
      "This object",
      /Dec 31, 2026, 5:00\sPM/,
    ]);
    await expect(rows.nth(2).getByRole("cell")).toHaveText([
      "analytics",
      "READ",
      "Inherited from schema main.ops",
      "No end",
    ]);
    await expect(page.getByText("Owned by Asha Rao.")).toBeVisible();
    await expect(page.getByRole("textbox", { name: "Object" })).toHaveCount(0);
    await expect(page.getByRole("button", { name: /Remove|Give access|Change end/ })).toHaveCount(0);
    const grants = sentAt(stubs, "GET", GRANTS_API);
    expect(grants.map((s) => new URL(s.request.url()).searchParams.get("object"))).toEqual(["table/tbl_order"]);
    // MANAGE is asked about the caller itself: no principal, so nothing is recorded.
    // So is READ, for the Query button.
    const asked = sentAt(stubs, "POST", EXPLAIN_API).map((s) => s.request.postDataJSON() as { verb: string });
    expect(asked.sort((a, b) => a.verb.localeCompare(b.verb))).toEqual([
      { verb: "MANAGE", object: "table/tbl_order" },
      { verb: "READ", object: "table/tbl_order" },
    ]);
    await expect(tab(page, "Permissions")).toHaveAttribute("aria-current", "page");
  });

  test("Grants: a MANAGE question that fails reads as no; the rows still show", async ({ page }) => {
    await open(page, `${ORDER_PAGE}?tab=grants`, {
      ...LOOKUP,
      [`GET ${GRANTS_API}`]: { json: GRANTS },
      [`POST ${EXPLAIN_API}`]: { status: 500, json: { error: { code: "internal", message: "x", support_id: "s" } } },
    });
    await expect(page.getByRole("region", { name: "Grants on table tbl_order" }).getByRole("row")).toHaveCount(4);
    await expect(page.getByRole("button", { name: /Remove|Give access|Change end/ })).toHaveCount(0);
  });

  test("Grants: grant READ to a team, then remove a direct grant after asking", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, { ...LOOKUP, ...MANAGER, [`GET ${GRANTS_API}`]: { json: GRANTS } });
    await tab(page, "Permissions").click();
    await expect(page).toHaveURL(/\?tab=grants$/);
    await page.getByRole("button", { name: "Give access" }).click();
    const dialog = page.getByRole("dialog", { name: "Give access to table tbl_order" });
    await dialog.getByRole("combobox", { name: "Grant to" }).selectOption(memberId("analytics"));
    await dialog.getByRole("combobox", { name: "Verb" }).selectOption("READ");
    await dialog.getByRole("button", { name: "Give access" }).click();
    await expect(page.getByRole("status").getByText("Granted READ to analytics.")).toBeVisible();
    expect(sentAt(stubs, "POST", GRANTS_API).map((s) => s.request.postDataJSON())).toEqual([
      { object: "table/tbl_order", grantee: memberId("analytics"), verbs: ["READ"] },
    ]);

    await page.getByRole("button", { name: "Remove WRITE from data-eng" }).click();
    await page.getByRole("dialog").getByRole("button", { name: "Remove" }).click();
    await expect(page.getByRole("status").getByText("Removed WRITE from data-eng.")).toBeVisible();
    expect(sentAt(stubs, "DELETE", GRANTS_API).map((s) => s.request.postDataJSON())).toEqual([
      { object: "table/tbl_order", grantee: memberId("data-eng"), verbs: ["WRITE"] },
    ]);
    // Inherited and role rows are not removed here.
    await expect(page.getByRole("button", { name: /^Remove (READ|MANAGE)/ })).toHaveCount(0);
  });

  test("a time-bound grant: the Grants tab shows its end and drops it after", async ({ page }) => {
    const ends = new Date(Date.parse(NOW) + 5 * 60_000).toISOString();
    const [first, ...rest] = GRANTS.items;
    const overrides: Overrides = {
      ...LOOKUP,
      ...MANAGER,
      [`GET ${GRANTS_API}`]: { json: { ...GRANTS, items: [{ ...first, expires_at: ends }, ...rest] } },
    };
    await page.clock.install({ time: new Date(NOW) });
    const stubs = await stubApi(page, overrides);
    await page.goto(`${ORDER_PAGE}?tab=grants`);
    await stubs.settled();
    const rows = page.getByRole("region", { name: "Grants on table tbl_order" }).getByRole("row");
    const change = page.getByRole("button", { name: "Change end of WRITE for data-eng" });
    await expect(rows.nth(1).getByRole("cell").nth(3)).toHaveText(/^Nov 28, 2026, 5:46\sPM\s*Change end$/);
    await expect(change).toBeVisible();

    // Past its end by this clock: the row says so and the server is asked; the row stays while the server has it.
    const before = sentAt(stubs, "GET", GRANTS_API).length;
    await page.clock.runFor(6 * 60_000);
    await expect(rows.nth(1).getByRole("cell").nth(3)).toHaveText(/^Ended Nov 28, 2026, 5:46\sPM\s*$/);
    await expect(change).toHaveCount(0);
    await expect.poll(() => sentAt(stubs, "GET", GRANTS_API).length).toBeGreaterThan(before);
    overrides[`GET ${GRANTS_API}`] = { json: { ...GRANTS, items: rest } };
    await page.clock.runFor(60_000);
    await expect(rows).toHaveCount(3);
    await expect(rows.filter({ hasText: "data-eng" })).toHaveCount(0);
  });

  test("a schema page lists its grants on their own tab, by the schema's id", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/main/sales?tab=grants", {
      ...lookupOf("sch_sales", "schema", "main.sales"),
      [`GET ${GRANTS_API}`]: { json: { items: [], warnings: [] } },
    });
    await expect(tab(page, "Permissions")).toHaveAttribute("aria-current", "page");
    await expect(page.getByText("No grants to show on this object.")).toBeVisible();
    const grants = sentAt(stubs, "GET", GRANTS_API);
    expect(grants.map((s) => new URL(s.request.url()).searchParams.get("object"))).toEqual(["schema/sch_sales"]);
  });

  const RUN = { id: "st-9", state: "running", compute: "default", submitted_at: NOW };
  const SAMPLE = {
    ...LOOKUP,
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
  const sampleTab = (page: Page) => tab(page, "Sample data").click();

  test("Sample: the compute comes first; nothing runs until asked, then LIMIT 100 on the person's compute", async ({
    page,
  }) => {
    const stubs = await open(page, ORDER_PAGE, SAMPLE);
    await sampleTab(page);
    const panel = shownPart(page);
    await expect(panel.getByText("SELECT * FROM main.sales.`order` LIMIT 100")).toBeVisible();
    await expect(panel.getByText("Runs on default. No estimate of what it reads.")).toBeVisible();
    expect(stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements")).toHaveLength(0);
    await panel.getByRole("button", { name: "Run sample" }).click();
    const grid = panel.getByRole("table", { name: "Sample data" });
    await expect(grid.getByRole("row")).toHaveCount(3);
    await expect(grid.getByRole("row").nth(1)).toContainText("9223372036854775807");
    await expect(grid.getByRole("row").nth(2)).toContainText("NULL");
    await expect(panel.getByText("2 rows · 0.012 credits")).toBeVisible();
    const runs = stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements");
    expect(runs.map((s) => s.request.postDataJSON() as unknown)).toEqual([
      { text: "SELECT * FROM main.sales.`order` LIMIT 100", compute: "default", wait_timeout: 0 },
    ]);
  });

  test("Sample: on a stopped compute the button says it starts it first", async ({ page }) => {
    const stopped = COMPUTES.items.filter((c) => c.name === "default").map((c) => ({ ...c, state: "stopped" }));
    await open(page, ORDER_PAGE, {
      ...SAMPLE,
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes": { json: { items: stopped } },
    });
    await sampleTab(page);
    const panel = shownPart(page);
    await expect(
      panel.getByText("default is stopped. Sampling starts it first, and it is billed while it runs."),
    ).toBeVisible();
    await expect(panel.getByRole("button", { name: "Start default and sample" })).toBeVisible();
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
  test.fixme("schema and catalog pages: storage and quotas", () => {});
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
      json: { items: [{ id: VOL, kind: "volume", full_name: "main.raw.landing" }] },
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
    await expect(tabs(page)).toHaveText(["Files", "Overview", "Permissions", "Details"]);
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
    await expect(
      page.getByRole("navigation", { name: "Folder" }).getByRole("button", { name: "incoming", exact: true }),
    ).toBeVisible();
    expect(stubs.listed.map((q) => [q.get("prefix"), q.get("delimiter")])).toEqual([
      [null, "/"],
      ["incoming/", "/"],
    ]);
  });

  test("a long folder is narrowed by the server to the names that start so; opening a folder ends that", async ({
    page,
  }) => {
    const stubs = await openVolume(page);
    await expect(page.getByRole("searchbox", { name: "Name starts with" })).toHaveCount(0);
    const many = Array.from({ length: 12 }, (_, i) => ({ ...entry(`day-${i}.csv`, 10), file_id: `fil_day${i}` }));
    await page.route(
      (u) => u.pathname === FILES_API,
      (route) => {
        const prefix = new URL(route.request().url()).searchParams.get("prefix") ?? "";
        const late = { ...entry("zone.csv", 10), file_id: "fil_zone" };
        if (prefix === "z") return route.fulfill({ json: { files: [late] } });
        if (prefix === "inc") return route.fulfill({ json: { files: [], folders: ["incoming/"] } });
        if (prefix === "")
          return route.fulfill({ json: { files: many, folders: ["incoming/"], next_page_token: "p2" } });
        return route.fallback();
      },
    );
    await page.reload();
    await stubs.settled();
    const find = page.getByRole("searchbox", { name: "Name starts with" });
    const rows = page.getByRole("table", { name: "Files" }).getByRole("row");
    await expect(rows).toHaveCount(14);
    // Not on the page read so far: only the server knows it.
    await find.fill("z");
    await expect(rows).toHaveCount(2);
    await expect(rows.nth(1)).toContainText("zone.csv");
    await expect(page).toHaveURL(/\?starts=z$/);
    await expect(find).toBeFocused();
    await find.fill("Z");
    await expect(page.getByText("No name here starts with this")).toBeVisible();
    await page.getByRole("button", { name: "Clear filter" }).click();
    await expect(rows).toHaveCount(14);
    await find.fill("inc");
    await expect(rows).toHaveCount(2);
    await page.getByRole("button", { name: "incoming/" }).click();
    await expect(page).toHaveURL(/\?prefix=incoming%2F$/);
    await expect(rows.nth(2)).toContainText("a.csv");
    await expect(find).toHaveCount(0);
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

  test("a CSV file's row does not lead to Load data yet: the server cannot load a file", async ({ page }) => {
    test.skip(TABLE_LOADS_SERVED, "the table load routes are served");
    await openVolume(page);
    await page.getByRole("button", { name: "incoming/" }).click();
    await page.getByRole("button", { name: "More actions: a.csv" }).click();
    await expect(page.getByRole("menuitem", { name: "Versions" })).toBeVisible();
    await expect(page.locator('main a[href*="__new-table"]')).toHaveCount(0);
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

  // The file actions' answers; a path is one encoded segment.
  const AT = `${FILES_API}/readme.txt`;
  const README = entry("readme.txt", 5);
  const CHANGED = {
    status: 409,
    json: {
      error: {
        code: "conflict",
        class: "KRISHIV_FILE_CHANGED",
        message: "The file changed since you read it.",
        hint: "Read it again.",
        support_id: "stub-409",
      },
    },
  };
  // Another file is at the new path: the same class, with the path in its details.
  const TAKEN = {
    status: 409,
    json: {
      error: {
        code: "conflict",
        class: "KRISHIV_FILE_CHANGED",
        message: "Another file is at `notes.txt`.",
        hint: "Nothing was moved.",
        details: { taken: "notes.txt" },
        support_id: "stub-409",
      },
    },
  };
  const BROKEN = {
    status: 503,
    json: { error: { code: "unavailable", class: "unavailable", message: "Try again.", support_id: "stub-503" } },
  };
  // Someone else wrote the file: every listing from now on has it 2 KiB long, at a newer version.
  const NEWER = { ...README, size: 2048, version: uuid(111), modified_at: "2026-12-12T10:30:00Z" };
  const writtenMeanwhile = (page: Page) =>
    page.route(
      (u) => u.pathname === FILES_API,
      (route) => route.fulfill({ json: { files: [NEWER] } }),
    );
  const inList = (page: Page, text: string) =>
    expect(page.getByRole("table", { name: "Files", includeHidden: true })).toContainText(text);
  const saved = (n: number, day: string) => ({
    version: `s${n}`,
    kind: "save",
    current: false,
    committed_at: `2026-12-${day}T09:00:00Z`,
    size: n,
    written_by: { kind: "user", id: "usr_ana", name: "Ana" },
  });
  const GONE = {
    file_id: README.file_id,
    version: uuid(900),
    deleted_at: "2026-12-12T09:00:00Z",
    versions: [saved(7, "11")],
    more_versions: false,
  };

  test("a file is renamed at the version seen; the folder is read again", async ({ page }) => {
    const stubs = await openVolume(page, {
      ...VOLUME,
      [`POST ${AT}:move`]: { json: { moved: 1, file: entry("notes.txt", 5) } },
    });
    const before = stubs.listed.length;
    await rowAction(page, "readme.txt", "Rename or move");
    const dialog = page.getByRole("dialog");
    const go = dialog.getByRole("button", { name: "Move" });
    await expect(dialog.getByLabel("New path in this volume")).toHaveValue("readme.txt");
    await expect(go).toBeDisabled();
    await dialog.getByLabel("New path in this volume").fill("notes.txt");
    await go.click();
    await expect(page.getByRole("status").filter({ hasText: "readme.txt is now at notes.txt" })).toBeVisible();
    await expect(dialog).toHaveCount(0);
    const [sent, ...more] = sentTo(stubs, `${AT}:move`);
    expect(more).toEqual([]);
    expect(sent?.postDataJSON()).toEqual({ to: "notes.txt", if_version: README.version });
    expect(sent?.headers()["idempotency-key"]).toBeTruthy();
    await expect.poll(() => stubs.listed.length).toBeGreaterThan(before);
  });

  test("a folder moves with every file in it, without a version", async ({ page }) => {
    const path = `${FILES_API}/incoming%2F:move`;
    const stubs = await openVolume(page, { ...VOLUME, [`POST ${path}`]: { json: { moved: 3 } } });
    await rowAction(page, "incoming", "Rename or move");
    const dialog = page.getByRole("dialog");
    await dialog.getByLabel("New path in this volume").fill("archive");
    await dialog.getByRole("button", { name: "Move" }).click();
    await expect(page.getByRole("status").filter({ hasText: "Moved 3 files to archive/" })).toBeVisible();
    expect(sentTo(stubs, path).map((r) => r.postDataJSON())).toEqual([{ to: "archive/" }]);
  });

  test("a move to a path that is taken stays in its dialog with the server's reason, and reads the folder again", async ({
    page,
  }) => {
    const stubs = await openVolume(page, { ...VOLUME, [`POST ${AT}:move`]: TAKEN });
    const before = stubs.listed.length;
    await rowAction(page, "readme.txt", "Rename or move");
    const dialog = page.getByRole("dialog");
    await dialog.getByLabel("New path in this volume").fill("notes.txt");
    await dialog.getByRole("button", { name: "Move" }).click();
    // The file is as it was, so the refusal is about something else: the server's sentence says what.
    await expect(dialog.getByRole("alert")).toHaveText("Another file is at `notes.txt`. Nothing was moved.");
    await expect(dialog.getByLabel("New path in this volume")).toHaveValue("notes.txt");
    await expect(dialog.getByRole("button", { name: "Move" })).toBeEnabled();
    expect(stubs.listed.length).toBeGreaterThan(before);
    await fitsEverywhere(page, dialog, { modal: true });
  });

  test("a folder's move that a taken path stops offers no Retry: it would stop there again", async ({ page }) => {
    await openVolume(page, { ...VOLUME, [`POST ${FILES_API}/incoming%2F:move`]: TAKEN });
    await rowAction(page, "incoming", "Rename or move");
    const dialog = page.getByRole("dialog");
    await dialog.getByLabel("New path in this volume").fill("archive");
    await dialog.getByRole("button", { name: "Move" }).click();
    await expect(dialog.getByRole("alert")).toContainText("Another file is at `notes.txt`.");
    await expect(dialog.getByRole("button", { name: "Move" })).toBeEnabled();
    await expect(dialog.getByRole("button", { name: "Retry" })).toHaveCount(0);
  });

  test("a rename of a file that changed moves nothing and says so; a second try names the version now shown", async ({
    page,
  }) => {
    const stubs = await openVolume(page, { ...VOLUME, [`POST ${AT}:move`]: CHANGED });
    await rowAction(page, "readme.txt", "Rename or move");
    const dialog = page.getByRole("dialog");
    await expect(dialog.getByText("5 bytes, modified Dec 11, 2026, 9:00 AM")).toBeVisible();
    await dialog.getByLabel("New path in this volume").fill("notes.txt");
    await writtenMeanwhile(page);
    const go = dialog.getByRole("button", { name: "Move" });
    await go.click();
    await expect(dialog.getByRole("alert")).toHaveText("Changed since you opened it");
    await expect(dialog.getByText("2 KiB, modified Dec 12, 2026, 10:30 AM")).toBeVisible();
    expect(sentTo(stubs, `${AT}:move`)).toHaveLength(1);
    await go.click();
    await expect.poll(() => sentTo(stubs, `${AT}:move`).length).toBe(2);
    expect(sentTo(stubs, `${AT}:move`).map((r) => r.postDataJSON())).toEqual([
      { to: "notes.txt", if_version: README.version },
      { to: "notes.txt", if_version: NEWER.version },
    ]);
  });

  test("after any other error a second try still names the version the person saw", async ({ page }) => {
    const stubs = await openVolume(page, { ...VOLUME, [`POST ${AT}:move`]: BROKEN });
    await rowAction(page, "readme.txt", "Rename or move");
    const dialog = page.getByRole("dialog");
    await dialog.getByLabel("New path in this volume").fill("notes.txt");
    await writtenMeanwhile(page);
    const go = dialog.getByRole("button", { name: "Move" });
    await go.click();
    await expect(dialog.getByRole("alert")).toHaveText("Try again.");
    await inList(page, "2 KiB");
    await expect(dialog.getByText("5 bytes, modified Dec 11, 2026, 9:00 AM")).toBeVisible();
    await go.click();
    await expect
      .poll(() => sentTo(stubs, `${AT}:move`).map((r) => (r.postDataJSON() as { if_version: string }).if_version))
      .toEqual([README.version, README.version]);
  });

  test("a path the server would refuse is said on its field and not sent; its own refusal shows there too", async ({
    page,
  }) => {
    const stubs = await openVolume(page, {
      ...VOLUME,
      [`POST ${AT}:move`]: {
        status: 400,
        json: {
          error: {
            code: "invalid_request",
            class: "KRISHIV_FILE_PATH_INVALID",
            message: "The path is not valid.",
            support_id: "stub-400",
          },
        },
      },
    });
    await rowAction(page, "readme.txt", "Rename or move");
    const dialog = page.getByRole("dialog");
    const field = dialog.getByLabel("New path in this volume");
    const go = dialog.getByRole("button", { name: "Move" });
    await field.fill(".versions/a");
    await expect(field).toHaveAccessibleDescription(
      "The folders .versions and .staging are kept for the volume itself.",
    );
    await expect(go).toBeDisabled();
    await axe(page);
    await field.fill("notes.txt");
    await expect(field).toHaveAttribute("aria-invalid", "false");
    expect(sentTo(stubs, `${AT}:move`)).toEqual([]);
    await go.click();
    await expect(field).toHaveAccessibleDescription("The path is not valid.");
    await expect(field).toHaveAttribute("aria-invalid", "true");
  });

  test("a folder of more than 1,000 files moves in parts; Retry goes on after a file changed", async ({ page }) => {
    const folder = `${FILES_API}/incoming%2F:move`;
    const big = {
      status: 409,
      json: {
        error: {
          code: "conflict",
          class: "KRISHIV_FOLDER_TOO_LARGE_TO_MOVE",
          message: "The folder has more than 1000 files.",
          support_id: "stub-409",
        },
      },
    };
    const day = (n: number) => `${FILES_API}/incoming%2Fday${n}%2F:move`;
    const stubs = await openVolume(page, {
      ...VOLUME,
      [`POST ${folder}`]: big,
      [`POST ${day(1)}`]: { json: { moved: 1000 } },
      [`POST ${day(2)}`]: [CHANGED, { json: { moved: 1 } }],
    });
    let left = ["incoming/day1/", "incoming/day2/"];
    await page.route(
      (u) => u.pathname === FILES_API && u.searchParams.get("prefix") === "incoming/",
      (route) => route.fulfill({ json: { files: [], folders: left } }),
    );
    await rowAction(page, "incoming", "Rename or move");
    const dialog = page.getByRole("dialog");
    await dialog.getByLabel("New path in this volume").fill("archive");
    await dialog.getByRole("button", { name: "Move" }).click();
    await expect(dialog.getByRole("alert")).toHaveText(
      "Stopped after 1,000 files: The file changed since you read it. Read it again.",
    );
    left = ["incoming/day2/"];
    await dialog.getByRole("button", { name: "Retry" }).click();
    await expect(page.getByRole("status").filter({ hasText: "Moved 1 file to archive/" })).toBeVisible();
    expect(sentTo(stubs, day(1)).map((r) => r.postDataJSON())).toEqual([{ to: "archive/day1/" }]);
    expect(sentTo(stubs, day(2)).map((r) => r.postDataJSON())).toEqual([
      { to: "archive/day2/" },
      { to: "archive/day2/" },
    ]);
  });

  test("a delete of a file that changed deletes nothing, says so and reads the folder again", async ({ page }) => {
    const stubs = await openVolume(page, { ...VOLUME, [`DELETE ${AT}`]: CHANGED });
    await writtenMeanwhile(page);
    await rowAction(page, "readme.txt", "Delete");
    await expect(page.getByRole("alert")).toHaveText("readme.txt was not deleted: changed since you opened it");
    await inList(page, "2 KiB");
    await expect(page.getByRole("button", { name: "Undo" })).toHaveCount(0);
    expect(stubs.sent.filter((s) => s.method === "DELETE")).toHaveLength(1);
  });

  test("a folder's page keeps an Undo for each delete, and leaves them behind", async ({ page }) => {
    await openVolume(page, {
      ...VOLUME,
      [`DELETE ${AT}`]: { json: { file_id: GONE.file_id, version: GONE.version } },
      [`POST ${FILES_API}/incoming%2F:move`]: { json: { moved: 3 } },
    });
    await rowAction(page, "readme.txt", "Delete");
    await expect(page.getByRole("button", { name: "Undo" })).toBeVisible();
    await rowAction(page, "incoming", "Rename or move");
    await page.getByRole("dialog").getByLabel("New path in this volume").fill("archive");
    await page.getByRole("dialog").getByRole("button", { name: "Move" }).click();
    await expect(page.getByRole("status").filter({ hasText: "Moved 3 files to archive/" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Undo" })).toBeVisible();
    await page.getByRole("button", { name: "incoming/" }).click();
    await expect(page.getByRole("button", { name: "Undo" })).toHaveCount(0);
    await expect(page.getByText("Moved 3 files to archive/")).toHaveCount(0);
  });

  test("a delete asks nothing, and Undo brings the same file back", async ({ page }) => {
    const stubs = await openVolume(page, {
      ...VOLUME,
      [`DELETE ${AT}`]: { json: { file_id: GONE.file_id, version: GONE.version } },
      [`GET ${AT}/versions`]: { json: { versions: [], deleted: [GONE] } },
      [`POST ${AT}:restore`]: { json: README },
    });
    await rowAction(page, "readme.txt", "Delete");
    await expect(page.getByRole("status").filter({ hasText: "readme.txt is deleted" })).toBeVisible();
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Undo" })).toBeFocused();
    await fitsEverywhere(page, page.getByRole("main"));
    const deleted = stubs.sent.filter((s) => s.method === "DELETE");
    expect(deleted.map((s) => new URL(s.request.url()).searchParams.get("if_version"))).toEqual([README.version]);
    await page.getByRole("button", { name: "Undo" }).click();
    await expect(page.getByRole("status").filter({ hasText: "readme.txt is back" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Undo" })).toHaveCount(0);
    expect(sentTo(stubs, `${AT}:restore`).map((r) => r.postDataJSON())).toEqual([
      { version: "s7", if_version: GONE.version, file_id: GONE.file_id },
    ]);
  });

  test("Undo says so when the volume holds no version of the file", async ({ page }) => {
    await openVolume(page, {
      ...VOLUME,
      [`DELETE ${AT}`]: { json: { file_id: GONE.file_id, version: GONE.version } },
      [`GET ${AT}/versions`]: { json: { versions: [], deleted: [{ ...GONE, versions: [] }] } },
    });
    await rowAction(page, "readme.txt", "Delete");
    await page.getByRole("button", { name: "Undo" }).click();
    await expect(page.getByRole("alert")).toHaveText(
      "readme.txt cannot come back: this volume holds no version of it.",
    );
    await expect(page.getByRole("button", { name: "Undo" })).toHaveCount(0);
  });

  test("a delete answered after the folder was left puts no Undo in the next one", async ({ page }) => {
    await openVolume(page, VOLUME);
    let answer = () => {};
    const held = new Promise<void>((done) => (answer = done));
    await page.route(
      (u) => u.pathname === AT,
      async (route) => {
        await held;
        await route.fulfill({ json: { file_id: GONE.file_id, version: GONE.version } });
      },
    );
    await rowAction(page, "readme.txt", "Delete");
    await page.getByRole("button", { name: "incoming/" }).click();
    await inList(page, "a.csv");
    const answered = page.waitForResponse((r) => r.request().method() === "DELETE");
    const reread = page.waitForResponse((r) => new URL(r.url()).pathname === FILES_API);
    answer();
    await answered;
    // The folder is read again after the answer was handled.
    await reread;
    await expect(page.getByText("readme.txt is deleted")).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Undo" })).toHaveCount(0);
  });

  test("a delete that fails takes the line of what was done before it away", async ({ page }) => {
    await openVolume(page, {
      ...VOLUME,
      [`DELETE ${AT}`]: BROKEN,
      [`POST ${FILES_API}/incoming%2F:move`]: { json: { moved: 3 } },
    });
    await rowAction(page, "incoming", "Rename or move");
    await page.getByRole("dialog").getByLabel("New path in this volume").fill("archive");
    await page.getByRole("dialog").getByRole("button", { name: "Move" }).click();
    await expect(page.getByText("Moved 3 files to archive/")).toBeVisible();
    await rowAction(page, "readme.txt", "Delete");
    await expect(page.getByRole("alert")).toHaveText("readme.txt was not deleted. Try again.");
    await expect(page.getByText("Moved 3 files to archive/")).toHaveCount(0);
  });

  test("in a volume that keeps no versions a delete asks first, and has no Undo", async ({ page }) => {
    const details = { kind: "managed", versions: false };
    const object = `GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/${VOL}` as const;
    const stubs = await openVolume(page, {
      ...VOLUME,
      [object]: { json: { ...(VOLUME[object] as { json: object }).json, details } },
      [`DELETE ${AT}`]: { json: { file_id: GONE.file_id, version: GONE.version } },
    });
    const deletes = () => stubs.sent.filter((s) => s.method === "DELETE").length;
    await rowAction(page, "readme.txt", "Delete");
    const dialog = page.getByRole("dialog", { name: "Delete readme.txt?" });
    await expect(dialog).toContainText("This volume keeps no versions, so the file cannot be brought back.");
    await axe(page);
    await fitsEverywhere(page, dialog, { modal: true });
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(dialog).toHaveCount(0);
    expect(deletes()).toBe(0);
    await rowAction(page, "readme.txt", "Delete");
    await dialog.getByRole("button", { name: "Delete" }).click();
    await expect(page.getByRole("status").filter({ hasText: "readme.txt is deleted" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Undo" })).toHaveCount(0);
    expect(deletes()).toBe(1);
  });

  test("Undo waits for a busy file; when it cannot come back, its deleted versions are one click away", async ({
    page,
  }) => {
    const busy = {
      status: 409,
      json: {
        error: { code: "conflict", class: "KRISHIV_FILE_BUSY", message: "The file is busy.", support_id: "stub-409" },
      },
    };
    const stubs = await openVolume(page, {
      ...VOLUME,
      [`DELETE ${AT}`]: { json: { file_id: GONE.file_id, version: GONE.version } },
      [`GET ${AT}/versions`]: { json: { versions: [], deleted: [GONE] } },
      [`POST ${AT}:restore`]: [busy, busy, CHANGED],
    });
    await rowAction(page, "readme.txt", "Delete");
    await page.getByRole("button", { name: "Undo" }).click();
    await expect(page.getByRole("button", { name: "Restoring…" })).toBeDisabled();
    await expect(page.getByRole("alert")).toHaveText(
      "readme.txt could not come back. The file changed since you read it. Read it again.",
    );
    expect(sentTo(stubs, `${AT}:restore`)).toHaveLength(3);
    await page.getByRole("button", { name: "Show its deleted versions" }).click();
    const dialog = page.getByRole("dialog", { name: "Restore a deleted file" });
    await expect(dialog.getByLabel("The file's path in this volume")).toHaveValue("readme.txt");
    await expect(dialog.getByRole("button", { name: /^Bring back the file deleted / })).toHaveCount(1);
  });

  test("a file's versions: the newest is the file as it is, an older one is put back", async ({ page }) => {
    const outside = { ...saved(3, "09"), version: "x3HL4kqtJvjVBH40N", kind: "outside", written_by: undefined };
    const stubs = await openVolume(page, {
      ...VOLUME,
      [`GET ${AT}/versions`]: { json: { versions: [{ ...saved(110, "11"), current: true }, saved(5, "10"), outside] } },
      [`POST ${AT}:restore`]: { json: README },
    });
    await rowAction(page, "readme.txt", "Versions");
    const dialog = page.getByRole("dialog", { name: "Versions of readme.txt" });
    const rows = dialog.getByRole("table").getByRole("row");
    await expect(rows).toHaveCount(4);
    await expect(rows.nth(1).getByRole("button")).toHaveCount(0);
    await expect(rows.nth(1).getByText("Current", { exact: true })).toBeVisible();
    await expect(dialog.getByText("Current", { exact: true })).toHaveCount(1);
    await axe(page);
    await fitsEverywhere(page, dialog, { modal: true });
    await rows
      .nth(2)
      .getByRole("button", { name: /^Restore the version of / })
      .click();
    await expect(page.getByRole("status").filter({ hasText: "readme.txt is back to its version of" })).toBeVisible();
    await expect(dialog).toHaveCount(0);
    expect(sentTo(stubs, `${AT}:restore`).map((r) => r.postDataJSON())).toEqual([
      { version: "s5", if_version: README.version },
    ]);
  });

  test("when the current version is not held, every version listed can be restored", async ({ page }) => {
    await openVolume(page, {
      ...VOLUME,
      [`GET ${AT}/versions`]: { json: { versions: [saved(5, "10"), saved(3, "09")] } },
    });
    await rowAction(page, "readme.txt", "Versions");
    const dialog = page.getByRole("dialog", { name: "Versions of readme.txt" });
    await expect(dialog.getByRole("button", { name: /^Restore the version of / })).toHaveCount(2);
    await expect(dialog.getByText("Current", { exact: true })).toHaveCount(0);
  });

  test("a file deleted earlier is found by its path and brought back; one with no version held has no button", async ({
    page,
  }) => {
    const older = { ...GONE, version: uuid(800), deleted_at: "2026-12-01T09:00:00Z", versions: [] };
    const stubs = await openVolume(page, {
      ...VOLUME,
      [`GET ${AT}/versions`]: { json: { versions: [], deleted: [GONE, older] } },
      [`GET ${FILES_API}/none.txt/versions`]: { json: { versions: [], deleted: [] } },
      [`POST ${AT}:restore`]: { json: README },
    });
    await page.getByRole("button", { name: "Restore a deleted file" }).click();
    const dialog = page.getByRole("dialog");
    const path = dialog.getByLabel("The file's path in this volume");
    const find = dialog.getByRole("button", { name: "Find" });
    await expect(find).toBeDisabled();
    await path.fill("none.txt");
    await find.click();
    await expect(dialog.getByText("No file was deleted at none.txt.")).toBeVisible();
    await path.fill("/readme.txt");
    await find.click();
    const rows = dialog.getByRole("table", { name: "Files deleted at readme.txt" }).getByRole("row");
    await expect(rows).toHaveCount(3);
    await expect(rows.nth(2)).toContainText("No version is held");
    await expect(rows.nth(2).getByRole("button")).toHaveCount(0);
    await axe(page);
    await fitsEverywhere(page, dialog, { modal: true });
    await rows
      .nth(1)
      .getByRole("button", { name: /^Bring back the file deleted / })
      .click();
    await expect(page.getByRole("status").filter({ hasText: "readme.txt is back" })).toBeVisible();
    await expect(dialog).toHaveCount(0);
    expect(sentTo(stubs, `${AT}:restore`).map((r) => r.postDataJSON())).toEqual([
      { version: "s7", if_version: GONE.version, file_id: GONE.file_id },
    ]);
  });

  test.fixme("metric views: the page follows the server's shapes", () => {});
});

// The second part (governance, cost and admin pages): `fixme` until the API's shapes are there.
test.describe("governed access", () => {
  test.fixme("tag a column PII from the table page's Columns tab", () => {});
  test.fixme("a tag-based mask and a row filter: create, then the Columns tab says 'masked for you'", () => {});
  test.fixme("hidden means absent: an object without USE is not in the tree, the search or a 404 page", () => {});
});

test.describe("cost control", () => {
  test.fixme("a team budget with a webhook: set it, see spend against it, the fired alert listed", () => {});
  test.fixme("cost per team and per query_tag on the Usage page", () => {});
  test.fixme("admin H2 secrets, H3 compute policies (a size refused), H4 notifications, H6 system health", () => {});
});

test("while the server cannot load a file, Load data is not found and asks nothing", async ({ page }) => {
  test.skip(TABLE_LOADS_SERVED, "the table load routes are served");
  const stubs = await stubApi(page);
  await page.goto("/w/acme/catalog/__new-table?volume=main.raw.landing&path=incoming%2Forders.csv");
  await expect(page.getByRole("heading", { name: "Not found", level: 1 })).toBeVisible();
  await stubs.idle();
  expect(stubs.sent.filter((s) => /\/(table-loads|lookup|volumes)/.test(s.path))).toEqual([]);
});

test.describe("Load data", () => {
  test.skip(!TABLE_LOADS_SERVED, "WR1-e2: the table load routes are not served yet");
  const PAGE = "/w/acme/catalog/__new-table?volume=main.raw.landing&path=incoming%2Forders.csv";
  // 50 rows: placed_on is text to the engine, 2 of its values are not dates (rows 4 and 9); amount has cents.
  const ROWS = Array.from({ length: 50 }, (_, i) => [
    String(100231 + i),
    i === 3 ? "unknown" : i === 8 ? "n/a" : `2026-01-${String((i % 28) + 1).padStart(2, "0")}`,
    `${i + 1}.50`,
  ]);
  const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
  const RUN = {
    kind: "table.load",
    state: "succeeded",
    target: { type: "volume", id: "vol_landing" },
    created_at: NOW,
  };
  type ResultPage = components["schemas"]["ResultPage"];
  /** A page of a result as the server answers it, from each column's name and type. */
  const resultPage = (columns: [string, string][], rows: string[][], next?: string): ResultPage => ({
    columns: columns.map(([name, type]) => ({ name, type, nullable: true })),
    rows,
    limits: { rows: 1000, bytes: 1 << 20 },
    ...(next === undefined ? {} : { next_page_token: next }),
  });
  const VERSIONS = `GET ${W}/volumes/vol_landing/files/incoming%2Forders.csv/versions` as const;
  const version = (v: string) => ({ json: { versions: [{ version: v, size: 9, current: true, modified_at: NOW }] } });
  const SOURCE = { volume: "vol_landing", path: "incoming/orders.csv", version: "v7" };
  const CSV = { type: "csv", header: true, separator: ",", encoding: "utf8" };
  const API: Overrides = {
    [VERSIONS]: version("v7"),
    [`GET ${W}/operations/op_read`]: { json: { ...RUN, id: "op_read" } },
    [`GET ${W}/table-loads/op_read/preview`]: {
      // A CSV file is read as text: every other type is the page's proposal.
      json: resultPage(
        ["order_id", "placed_on", "amount"].map((name) => [name, "string"]),
        ROWS,
      ),
    },
    [`GET ${W}/operations/op_read_2`]: { json: { ...RUN, id: "op_read_2" } },
    [`GET ${W}/operations/op_write`]: { json: { ...RUN, id: "op_write" } },
    [`GET ${W}/lookup`]: { json: { items: [{ id: "tbl_orders", kind: "table", full_name: "main.raw.orders" }] } },
  };
  /** The page, with `POST table-loads` answering op_read (op_read_2 for a later preview) or op_write; each request kept. */
  async function openPage(page: Page, overrides: Overrides = {}) {
    await page.clock.setFixedTime(new Date(NOW));
    const stubs = await stubApi(page, { ...API, ...overrides });
    const runs: Request[] = [];
    await page.route(
      (u) => u.pathname === `${W}/table-loads`,
      (route) => {
        runs.push(route.request());
        const preview = (route.request().postDataJSON() as { mode: string }).mode === "preview";
        const id = !preview ? "op_write" : runs.length === 1 ? "op_read" : "op_read_2";
        return route.fulfill({ status: 202, json: { ...RUN, state: "pending", id } });
      },
    );
    await page.route(
      (u) =>
        u.pathname === `${W}/lookup` &&
        u.searchParams.get("kind") === "volume" &&
        u.searchParams.get("name") === "main.raw.landing",
      async (route) => {
        stubs.sent.push({ method: "GET", path: `${W}/lookup`, request: route.request() });
        await route.fulfill({
          json: { items: [{ id: "vol_landing", kind: "volume", full_name: "main.raw.landing" }] },
        });
      },
    );
    await page.goto(PAGE);
    await stubs.settled();
    return { stubs, runs };
  }
  const readFile = (page: Page) => page.getByRole("button", { name: "Read the first 1,000 rows" }).click();
  /** Reads the file and answers the column with misfits: the load can start. */
  async function toLoad(page: Page, choice: string) {
    await readFile(page);
    await page
      .getByRole("group", { name: /placed_on/ })
      .getByLabel(choice)
      .check();
  }
  /** Shows how the file was read and a type to choose above each column. */
  const change = (page: Page) => page.getByRole("button", { name: "Change columns" }).click();
  const facts = (page: Page) => page.getByRole("region", { name: "Before you start" });
  const create = (page: Page) => page.getByRole("button", { name: "Create the table" });
  const onSource = (page: Page) =>
    expect(page.getByRole("listitem").filter({ hasText: "Source" })).toHaveAttribute("aria-current", "step");
  const EMPTY = "Keep the column date; those 2 become empty";
  const typeOf = (page: Page, column: string) => page.getByRole("combobox", { name: `Type of ${column}` });

  test("preview: the current version read on the person's compute, types proposed, 2 rows that are not dates raised", async ({
    page,
  }) => {
    const { runs } = await openPage(page);
    await expect(page.getByText("incoming/orders.csv in main.raw.landing", { exact: true })).toBeVisible();
    expect(runs).toHaveLength(0);
    await readFile(page);
    // The types are said; choosing them is one step away.
    await expect(page.getByRole("cell", { name: "decimal(10,2)", exact: true })).toBeVisible();
    await expect(typeOf(page, "placed_on")).toHaveCount(0);
    await axe(page);
    await change(page);
    await expect(typeOf(page, "placed_on")).toHaveValue("date");
    expect(runs.map((r) => r.postDataJSON() as unknown)).toEqual([
      { compute: "default", source: SOURCE, format: CSV, mode: "preview" },
    ]);
    await expect(typeOf(page, "order_id")).toHaveValue("bigint");
    await expect(typeOf(page, "amount")).toHaveValue("decimal(10,2)");
    const raised = page.getByRole("group", { name: /2 rows in placed_on do not read as date/ });
    await expect(raised).toContainText('(for example "unknown" in row 4)');
    await expect(typeOf(page, "placed_on")).toHaveAttribute("aria-invalid", "true");
    await expect(page.getByRole("cell", { name: "unknown does not read as date" })).toBeVisible();
    await expect(page.getByText("Showing 50 of the 50 rows read.", { exact: false })).toBeVisible();
    await axe(page);
    await expect(create(page)).toBeDisabled();
    await raised.getByLabel("Stop; I will fix the file").check();
    await expect(page.getByText("Stopped: fix the file")).toBeVisible();
    await expect(create(page)).toBeDisabled();
    await raised.getByLabel("Keep the column date; those 2 become empty").check();
    await expect(create(page)).toBeEnabled();
    // A type the values fit needs no choice; another option reads the file again before going on.
    await typeOf(page, "placed_on").selectOption("string");
    await expect(raised).toHaveCount(0);
    await page.getByLabel("First row holds the column names").uncheck();
    await expect(create(page)).toBeDisabled();
    await expect(page.getByRole("button", { name: "Read again with these options" })).toBeVisible();
  });

  test("the keyboard's place follows the page when the pressed button goes away", async ({ page }) => {
    await openPage(page);
    await page.getByRole("button", { name: "Read the first 1,000 rows" }).focus();
    await page.keyboard.press("Enter");
    await expect(page.locator("#nt-preview")).toBeFocused();
    await page
      .getByRole("group", { name: /placed_on/ })
      .getByLabel(EMPTY)
      .check();
    await create(page).focus();
    await page.keyboard.press("Enter");
    await expect(page.locator("#nt-after")).toBeFocused();
    await page.getByRole("button", { name: "Load another file" }).focus();
    await page.keyboard.press("Enter");
    await expect(page.locator("#nt-volume")).toBeFocused();
  });

  test("a turned tablet or a resized window keeps what was read and chosen", async ({ page }) => {
    const { runs } = await openPage(page);
    await toLoad(page, EMPTY);
    await page.getByLabel("Table", { exact: true }).fill("orders_kept");
    for (const width of [1024, 800, 360, 1280]) {
      await page.setViewportSize({ width, height: 900 });
      await expect(page.getByLabel(EMPTY), String(width)).toBeChecked();
      await expect(page.getByLabel("Table", { exact: true }), String(width)).toHaveValue("orders_kept");
      await expect(create(page), String(width)).toBeEnabled();
    }
    expect(runs).toHaveLength(1);
  });

  test("reading again with other options shows the new columns, not the first read's", async ({ page }) => {
    const { runs } = await openPage(page, {
      [`GET ${W}/table-loads/op_read_2/preview`]: {
        json: resultPage([["only", "string"]], [["  "], ["12"], ["13"]]),
      },
    });
    await readFile(page);
    await change(page);
    await expect(typeOf(page, "order_id")).toBeVisible();
    await page.getByLabel("Separator").selectOption({ label: "Semicolon" });
    await page.getByRole("button", { name: "Read again with these options" }).click();
    await expect(typeOf(page, "only")).toHaveValue("bigint");
    await expect(typeOf(page, "order_id")).toHaveCount(0);
    await expect(page.getByRole("group", { name: /1 row in only does not read as bigint/ })).toBeVisible();
    expect(runs[1]?.postDataJSON()).toMatchObject({ mode: "preview", format: { ...CSV, separator: ";" } });
  });

  const RESULT = `${W}/table-loads/op_read/preview`;
  /** The read's result in pages: `answer` gets each page token asked for, after it is recorded. */
  async function resultPages(page: Page, answer: (token: string | null) => { status?: number; json: unknown }) {
    const tokens: (string | null)[] = [];
    await page.route(
      (u) => u.pathname === RESULT,
      (route) => {
        const token = new URL(route.request().url()).searchParams.get("page_token");
        tokens.push(token);
        return route.fulfill(answer(token));
      },
    );
    return tokens;
  }

  test("a result page that fails is asked for once, and Retry asks for it again", async ({ page }) => {
    await openPage(page);
    let down = true;
    const tokens = await resultPages(page, (token) => {
      if (token === null) return { json: resultPage([["n", "string"]], [["1"]], "p2") };
      if (down)
        return { status: 503, json: { error: { code: "unavailable", message: "Try later.", support_id: "stub-503" } } };
      return { json: resultPage([["n", "string"]], [["2"]]) };
    });
    await readFile(page);
    const failed = page.getByRole("alert").filter({ hasText: "Try later." });
    await expect(failed).toBeVisible();
    // Long enough for a loop of requests to show.
    await page.waitForTimeout(500);
    expect(tokens).toEqual([null, "p2"]);
    down = false;
    await failed.getByRole("button", { name: "Try again" }).click();
    await change(page);
    await expect(typeOf(page, "n")).toHaveValue("bigint");
    expect(tokens).toEqual([null, "p2", "p2"]);
  });

  test("a preview the server no longer keeps: Retry reads the file again", async ({ page }) => {
    const { runs } = await openPage(page);
    const tokens = await resultPages(page, () => ({
      status: 410,
      json: {
        error: {
          code: "not_found",
          class: "KRISHIV_STATEMENT_EXPIRED",
          message: "This query's result is no longer kept. Run it again.",
          support_id: "stub-410",
        },
      },
    }));
    await readFile(page);
    const failed = page.getByRole("alert").filter({ hasText: "This query's result is no longer kept." });
    await expect(failed).toBeVisible();
    expect(tokens).toEqual([null]);
    expect(runs).toHaveLength(1);
    await failed.getByRole("button", { name: "Try again" }).click();
    await expect.poll(() => runs.length).toBe(2);
    expect(runs[1]?.postDataJSON()).toMatchObject({ mode: "preview" });
  });

  test("another file chosen while the first one's reading starts is read itself, and the first is dropped", async ({
    page,
  }) => {
    const { runs } = await openPage(page, {
      [`GET ${W}/volumes/vol_landing/files/other.csv/versions`]: version("v9"),
    });
    let release = () => {};
    const held = new Promise<void>((done) => (release = done));
    let asked = false;
    await page.route(
      (u) => u.pathname.endsWith("/files/incoming%2Forders.csv/versions"),
      async (route) => {
        asked = true;
        await held;
        await route.fulfill(version("v7"));
      },
    );
    await readFile(page);
    await expect.poll(() => asked).toBe(true);
    await page.getByRole("button", { name: "Choose another file" }).click();
    await page.getByLabel("Or a file already in the volume").fill("other.csv");
    await page.getByRole("button", { name: "Use this file" }).click();
    await change(page);
    await expect(typeOf(page, "order_id")).toBeVisible();
    const late = page.waitForResponse((r) => r.url().endsWith("orders.csv/versions?page_size=1"));
    release();
    await late;
    await page.waitForTimeout(300);
    expect(runs.map((r) => (r.postDataJSON() as { source: unknown }).source)).toEqual([
      { volume: "vol_landing", path: "other.csv", version: "v9" },
    ]);
    await expect(typeOf(page, "order_id")).toBeVisible();
    await expect(page.getByRole("alert")).toHaveCount(0);
  });

  /** Holds the lookup of a volume until the test lets it go, then answers with these items. */
  async function holdLookup(page: Page, name: string, items: unknown[]) {
    let release = () => {};
    const held = new Promise<void>((done) => (release = done));
    const seen = { asked: false };
    const of = (u: URL) => u.pathname === `${W}/lookup` && u.searchParams.get("name") === name;
    await page.route(of, async (route) => {
      seen.asked = true;
      await held;
      await route.fulfill({ json: { items } });
    });
    return async () => {
      const late = page.waitForResponse((r) => of(new URL(r.url())));
      expect(seen.asked).toBe(true);
      release();
      await late;
    };
  }

  test("a second file named while the first one's volume is looked up is the only one read", async ({ page }) => {
    const { runs } = await openPage(page, {
      [`GET ${W}/volumes/vol_second/files/other.csv/versions`]: version("v9"),
    });
    const volume = (id: string, name: string) => [{ id, kind: "volume", full_name: name }];
    const first = await holdLookup(page, "main.raw.landing", volume("vol_landing", "main.raw.landing"));
    const second = await holdLookup(page, "main.raw.second", volume("vol_second", "main.raw.second"));
    await page.goto("/w/acme/catalog/__new-table");
    for (const [name, file] of [
      ["main.raw.landing", "incoming/orders.csv"],
      ["main.raw.second", "other.csv"],
    ] as const) {
      const lookup = page.waitForRequest((r) => r.url().includes("/lookup?") && r.url().includes(name));
      await page.getByLabel("Volume", { exact: true }).fill(name);
      await page.getByLabel("Or a file already in the volume").fill(file);
      await page.getByRole("button", { name: "Use this file" }).click();
      await lookup;
    }
    await first();
    await page.waitForTimeout(300);
    await second();
    await change(page);
    await expect(typeOf(page, "order_id")).toBeVisible();
    expect(runs.map((r) => (r.postDataJSON() as { source: unknown }).source)).toEqual([
      { volume: "vol_second", path: "other.csv", version: "v9" },
    ]);
  });

  test("a late answer about the file before does not take away the error about this one", async ({ page }) => {
    await openPage(page);
    const letGo = await holdLookup(page, "main.raw.slow", []);
    const lookup = page.waitForRequest((r) => r.url().includes("main.raw.slow") && r.url().includes("/lookup?"));
    await page.goto("/w/acme/catalog/__new-table?volume=main.raw.slow&path=a.csv");
    await lookup;
    await page.getByRole("button", { name: "Choose another file" }).click();
    await page.getByLabel("Volume", { exact: true }).fill("main.raw.orders");
    await page.getByLabel("Or a file already in the volume").fill("x.csv");
    await page.getByRole("button", { name: "Use this file" }).click();
    const alert = page.getByRole("alert");
    await expect(alert).toHaveText("main.raw.orders is not a volume you can use.");
    await letGo();
    await page.waitForTimeout(300);
    await expect(alert).toHaveText("main.raw.orders is not a volume you can use.");
  });

  test("another file gets a table of its own: the name and 'add the rows' of the file before are not kept", async ({
    page,
  }) => {
    await openPage(page, {
      [`GET ${W}/volumes/vol_landing/files/other.csv/versions`]: version("v9"),
      [`GET ${W}/table-loads/op_read_2/preview`]: API[`GET ${W}/table-loads/op_read/preview`],
    });
    await toLoad(page, EMPTY);
    const table = page.getByRole("textbox", { name: "Table" });
    await table.fill("mine");
    await page.getByLabel("Add the rows to an existing table (columns matched by name)").check();
    // Looking at the columns again keeps what was typed.
    await change(page);
    await page.getByRole("button", { name: "Done", exact: true }).click();
    await expect(table).toHaveValue("mine");
    await page.getByRole("button", { name: "Choose another file" }).click();
    await page.getByLabel("Or a file already in the volume").fill("other.csv");
    await page.getByRole("button", { name: "Use this file" }).click();
    await page
      .getByRole("group", { name: /placed_on/ })
      .getByLabel(EMPTY)
      .check();
    await expect(table).toHaveValue("other");
    await expect(page.getByLabel("Create a new table")).toBeChecked();
  });

  test("1,000 rows are enough for the columns although the result goes on", async ({ page }) => {
    await openPage(page);
    const rows = Array.from({ length: 1000 }, (_, i) => [String(i)]);
    const tokens = await resultPages(page, () => ({
      json: resultPage([["n", "string"]], rows, "p2"),
    }));
    await readFile(page);
    await change(page);
    await expect(typeOf(page, "n")).toHaveValue("bigint");
    expect(tokens).toEqual([null]);
  });

  test("create the table: the page says what the request asks, sent with an Idempotency-Key, and what to do next", async ({
    page,
  }) => {
    const { runs } = await openPage(page);
    await toLoad(page, EMPTY);
    await expect(page.getByRole("textbox", { name: "Catalog" })).toHaveValue("main");
    await expect(page.getByRole("textbox", { name: "Schema" })).toHaveValue("raw");
    await expect(page.getByRole("textbox", { name: "Table" })).toHaveValue("orders");
    const before = facts(page);
    await expect(before).toContainText("incoming/orders.csv");
    await expect(before).toContainText("New table main.raw.orders");
    await expect(before).toContainText("Columns 3 of 3");
    await expect(before).toContainText("Values that do not fit become empty in placed_on.");
    await axe(page);
    await page.getByLabel("Add the rows to an existing table (columns matched by name)").check();
    await expect(before).toContainText("Adds rows to main.raw.orders");
    await page.getByLabel("Create a new table").check();
    await create(page).click();
    const after = page.getByRole("region", { name: "After the load" });
    await expect(after.getByRole("status")).toHaveText("The rows are in main.raw.orders.");
    await expect(after.getByRole("link", { name: "Query the table" })).toHaveAttribute(
      "href",
      "/w/acme/sql?from=main.raw.orders",
    );
    await expect(after.getByRole("link", { name: "Open the table" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/main/raw/orders",
    );
    await expect(after.getByRole("link", { name: "Give access" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/main/raw/orders?tab=grants",
    );
    await expect(create(page)).toHaveCount(0);
    await axe(page);
    expect(runs).toHaveLength(2);
    expect(runs[1]?.postDataJSON()).toEqual({
      compute: "default",
      source: SOURCE,
      format: CSV,
      mode: "create",
      target: { catalog: "main", schema: "raw", table: "orders" },
      columns: [
        { name: "order_id", type: "bigint", misfit: "fail" },
        { name: "placed_on", type: "date", misfit: "empty" },
        { name: "amount", type: "decimal(10,2)", misfit: "fail" },
      ],
    });
    expect(runs[1]?.headers()["idempotency-key"]).toBeTruthy();
    await after.getByRole("button", { name: "Load another file" }).click();
    await onSource(page);
    expect(runs).toHaveLength(2);
  });

  type ErrorBody = components["schemas"]["ErrorBody"]["error"];
  const failedWrite = (error: Omit<ErrorBody, "support_id">): Overrides => ({
    [`GET ${W}/operations/op_write`]: {
      json: { ...RUN, id: "op_write", state: "failed", error: { ...error, support_id: "stub-load" } },
    },
  });

  test("a row over the page limit is said under the preview", async ({ page }) => {
    await openPage(page);
    await resultPages(page, (token) => ({
      json:
        token === null
          ? { ...resultPage([["n", "string"]], [["1"]], "p2"), oversized_row: true }
          : resultPage([["n", "string"]], [["2"]]),
    }));
    await readFile(page);
    await expect(page.getByText("Showing 2 of the 2 rows read.")).toBeVisible();
    await expect(page.getByText("At least one of the rows read is larger than 16 MiB.")).toBeVisible();
  });

  test("a load that ended in a state the page does not know: not asked again, and not offered again", async ({
    page,
  }) => {
    const { stubs, runs } = await openPage(page, {
      [`GET ${W}/operations/op_write`]: { json: { ...RUN, id: "op_write", state: "expired", finished_at: NOW } },
    });
    await toLoad(page, EMPTY);
    await create(page).click();
    await expect(page.getByText("It is not known whether the rows reached main.raw.orders.")).toBeVisible();
    await expect(create(page)).toHaveCount(0);
    // Longer than the pause between two reads of an operation.
    await page.waitForTimeout(1_500);
    expect(stubs.sent.filter((s) => s.path.endsWith("/operations/op_write"))).toHaveLength(1);
    expect(runs).toHaveLength(2);
  });

  test("a failed write shows the server's sentence and stays on the page; a retry is a new load", async ({ page }) => {
    const { runs } = await openPage(
      page,
      failedWrite({
        code: "invalid_request",
        class: "CAST_INVALID_INPUT",
        message: "The value 'soon' cannot be cast to DATE.",
      }),
    );
    await toLoad(page, "Make the column text");
    await expect(page.getByRole("cell", { name: "string", exact: true })).toBeVisible();
    await create(page).click();
    await expect(page.getByRole("alert")).toHaveText("The value 'soon' cannot be cast to DATE.");
    await expect(page).toHaveURL(/__new-table/);
    await create(page).click();
    await expect.poll(() => runs.length).toBe(3);
    const keys = runs.slice(1).map((r) => r.headers()["idempotency-key"]);
    expect(keys[0]).not.toBe(keys[1]);
  });

  test("an answer that never came: the retry sends the same load with the same key", async ({ page }) => {
    await openPage(page);
    await toLoad(page, EMPTY);
    const sent: (string | undefined)[] = [];
    await page.route(
      (u) => u.pathname === `${W}/table-loads`,
      (route) => {
        sent.push(`${route.request().headers()["idempotency-key"] ?? ""} ${route.request().postData() ?? ""}`);
        if (sent.length === 1) return route.abort("connectionreset");
        // A refusal before the server looks at the key says nothing about the first request.
        if (sent.length === 2)
          return route.fulfill({
            status: 429,
            json: { error: { code: "rate_limited", message: "Too many requests.", support_id: "stub-429" } },
          });
        return route.fulfill({ status: 202, json: { ...RUN, id: "op_write" } });
      },
    );
    await create(page).click();
    // The load may have been taken: it is not made another one by an edit, nor after a retry that is refused.
    const heldAsSent = async () => {
      for (const name of ["Catalog", "Schema", "Table"])
        await expect(page.getByRole("textbox", { name, exact: true })).toBeDisabled();
      await expect(page.getByLabel("Create a new table")).toBeDisabled();
      for (const name of ["Choose another file", "Change columns"])
        await expect(page.getByRole("button", { name })).toBeDisabled();
      await expect(page.getByText("It is not known whether the rows reached main.raw.orders.")).toBeVisible();
      await expect(page.getByRole("link", { name: "Open the table" })).toBeVisible();
    };
    const alert = page.getByRole("alert");
    await expect(alert).toBeVisible();
    await heldAsSent();
    await alert.getByRole("button").click();
    await expect(alert).toContainText("Too many requests.");
    await heldAsSent();
    await create(page).click();
    await expect(page.getByText("The rows are in main.raw.orders.")).toBeVisible();
    expect(sent).toHaveLength(3);
    expect(new Set(sent).size).toBe(1);
  });

  for (const [what, path] of [
    ["start", `${W}/table-loads`],
    ["status", `${W}/operations/op_write`],
  ] as const)
    test(`a load whose ${what} has no answer can be left: the page says it may be there`, async ({ page }) => {
      await openPage(page);
      await toLoad(page, EMPTY);
      await page.route(
        (u) => u.pathname === path,
        (route) =>
          route.fulfill({
            status: 503,
            json: { error: { code: "unavailable", message: "Try later.", support_id: "stub-503" } },
          }),
      );
      await create(page).click();
      await expect(page.getByText("It is not known whether the rows reached main.raw.orders.")).toBeVisible();
      await page.getByRole("button", { name: "Start over" }).click();
      await onSource(page);
      await expect(page.getByText("It is not known", { exact: false })).toHaveCount(0);
    });

  test("a load the server refused can be changed and sent again", async ({ page }) => {
    await openPage(page);
    await toLoad(page, EMPTY);
    await page.route(
      (u) => u.pathname === `${W}/table-loads`,
      (route) =>
        route.fulfill({
          status: 409,
          json: {
            error: {
              code: "conflict",
              class: "KRISHIV_CONFLICT",
              message: "The table exists.",
              support_id: "stub-409",
            },
          },
        }),
    );
    await create(page).click();
    await expect(page.getByRole("alert")).toBeVisible();
    await expect(page.getByRole("textbox", { name: "Table", exact: true })).toBeEnabled();
    await expect(page.getByRole("button", { name: "Start over" })).toHaveCount(0);
  });

  test("a file changed since the preview is not loaded: it is read again and its columns checked", async ({ page }) => {
    const { runs } = await openPage(page, {
      ...failedWrite({ code: "conflict", class: "KRISHIV_FILE_CHANGED", message: "The file changed." }),
      [`GET ${W}/table-loads/op_read_2/preview`]: API[`GET ${W}/table-loads/op_read/preview`],
    });
    await toLoad(page, EMPTY);
    await create(page).click();
    const alert = page.getByRole("alert");
    await expect(alert).toContainText("The file changed after you read it, so nothing was loaded.");
    await expect(create(page)).toBeDisabled();
    await page.route(
      (u) => u.pathname.endsWith("/versions"),
      (route) => route.fulfill(version("v8")),
    );
    await alert.getByRole("button", { name: "Read the file again" }).click();
    await expect.poll(() => runs.length).toBe(3);
    expect(runs[2]?.postDataJSON()).toMatchObject({ mode: "preview", source: { ...SOURCE, version: "v8" } });
    await expect(page.getByRole("group", { name: /placed_on/ })).toBeVisible();
    await expect(create(page)).toBeDisabled();
  });

  test("an outcome nobody knows sends the person to the table, not to a second load", async ({ page }) => {
    const { runs } = await openPage(
      page,
      failedWrite({ code: "unavailable", class: "KRISHIV_LOAD_OUTCOME_UNKNOWN", message: "The outcome is unknown." }),
    );
    await toLoad(page, EMPTY);
    await page.getByLabel("Add the rows to an existing table", { exact: false }).check();
    const add = page.getByRole("button", { name: "Add the rows" });
    await add.click();
    const alert = page.getByRole("alert");
    await expect(alert).toContainText("It is not known whether the rows reached main.raw.orders.");
    await expect(alert.getByRole("link", { name: "Open the table" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/main/raw/orders",
    );
    await expect(add).toHaveCount(0);
    // Neither the other mode nor another case of the name makes it another table.
    await page.getByLabel("Create a new table").check();
    const table = page.getByLabel("Table", { exact: true });
    await table.fill("Orders");
    await expect(alert).toBeVisible();
    await expect(create(page)).toHaveCount(0);
    // Another table is another load; coming back to the first one is not.
    await table.fill("orders_2");
    await expect(alert).toHaveCount(0);
    await expect(create(page)).toBeEnabled();
    await table.fill("orders");
    await expect(create(page)).toHaveCount(0);
    expect(runs).toHaveLength(2);
    // Starting over is the person's own decision.
    await alert.getByRole("button", { name: "Start over" }).click();
    await onSource(page);
    expect(runs).toHaveLength(2);
  });

  test("the table and mode stay as sent while a load runs, so its end is said about them", async ({ page }) => {
    await openPage(
      page,
      failedWrite({ code: "unavailable", class: "KRISHIV_LOAD_OUTCOME_UNKNOWN", message: "The outcome is unknown." }),
    );
    await toLoad(page, EMPTY);
    let over = false;
    await page.route(
      (u) => u.pathname === `${W}/operations/op_write`,
      (route) => (over ? route.fallback() : route.fulfill({ json: { ...RUN, id: "op_write", state: "running" } })),
    );
    await create(page).click();
    for (const name of ["Catalog", "Schema", "Table"])
      await expect(page.getByRole("textbox", { name, exact: true })).toBeDisabled();
    await expect(page.getByLabel("Create a new table")).toBeDisabled();
    over = true;
    await expect(page.getByRole("alert")).toContainText("It is not known whether the rows reached main.raw.orders.");
    await expect(page.getByLabel("Table", { exact: true })).toBeEnabled();
  });

  test("a column of a type a load cannot write is shown, named as left out, and not sent", async ({ page }) => {
    const { runs } = await openPage(page, {
      [`GET ${W}/table-loads/op_read/preview`]: {
        json: resultPage(
          [
            ["id", "bigint"],
            ["photo", "binary"],
          ],
          [["1", "AAE="]],
        ),
      },
    });
    await readFile(page);
    await change(page);
    await expect(typeOf(page, "id")).toHaveValue("bigint");
    await expect(typeOf(page, "photo")).toHaveCount(0);
    await expect(page.getByText("binary, left out")).toBeVisible();
    await expect(page.getByText("1 column is left out", { exact: false })).toContainText("photo");
    await expect(facts(page)).toContainText("Columns 1 of 2");
    await create(page).click();
    await expect.poll(() => runs.length).toBe(2);
    expect(runs[1]?.postDataJSON()).toMatchObject({ columns: [{ name: "id", type: "bigint", misfit: "fail" }] });
  });

  test("a file the volume holds no version of is not read", async ({ page }) => {
    const { runs } = await openPage(page, { [VERSIONS]: { json: { versions: [] } } });
    await readFile(page);
    await expect(page.getByRole("alert")).toHaveText("The volume holds no version of this file. Upload it again.");
    expect(runs).toHaveLength(0);
  });

  test("upload a file to a volume, then preview it", async ({ page }) => {
    const STORE = "http://store.test:9000";
    await page.route(`${STORE}/**`, async (route) => {
      const cors = {
        "access-control-allow-origin": (await route.request().headerValue("origin")) ?? "*",
        "access-control-allow-methods": "PUT",
        "access-control-allow-headers": "x-amz-checksum-sha256",
        "access-control-expose-headers": "ETag",
      };
      if (route.request().method() === "OPTIONS") return route.fulfill({ status: 204, headers: cors });
      return route.fulfill({ status: 200, headers: { ...cors, etag: '"e1"' } });
    });
    const FILES = `${W}/volumes/vol_landing/files`;
    await page.clock.setFixedTime(new Date(NOW));
    const stubs = await stubApi(page, {
      ...API,
      [`GET ${W}/lookup`]: {
        json: { items: [{ id: "vol_landing", kind: "volume", full_name: "main.raw.landing" }] },
      },
      [`GET ${FILES}/orders.csv/versions`]: version("v1"),
      [`POST ${FILES}:upload`]: {
        status: 201,
        json: {
          handle: "fwh_1",
          file_id: "fil_1",
          expires_at: "2026-12-13T08:00:00Z",
          parts: [{ number: 1, url: `${STORE}/lake/orders.csv?partNumber=1`, headers: [] }],
        },
      },
      [`POST ${FILES}:complete`]: {
        json: { path: "orders.csv", file_id: "fil_1", size: 3, version: "v1", modified_at: NOW },
      },
    });
    await page.route(
      (u) => u.pathname === `${W}/table-loads`,
      (route) => route.fulfill({ status: 202, json: { ...RUN, id: "op_read" } }),
    );
    await page.goto("/w/acme/catalog/__new-table");
    await stubs.settled();
    await page.getByLabel("Volume", { exact: true }).fill("main.raw.landing");
    await page
      .getByLabel("Upload a file", { exact: true })
      .setInputFiles({ name: "orders.csv", mimeType: "text/csv", buffer: Buffer.from("a,b") });
    await change(page);
    await expect(typeOf(page, "placed_on")).toHaveValue("date");
    await expect(page).toHaveURL(/\?volume=main\.raw\.landing&path=orders\.csv$/);
    expect(stubs.sent.filter((s) => s.path === `${FILES}:complete`)).toHaveLength(1);
    // The volume is looked up as a volume: a table of that name is not an answer.
    const kinds = stubs.sent
      .filter((s) => s.path === `${W}/lookup`)
      .map((s) => new URL(s.request.url()).searchParams.get("kind"));
    expect([...new Set(kinds)]).toEqual(["volume"]);
  });

  test("a link to a file outside the volume, or to no volume, shows the source again and reads nothing", async ({
    page,
  }) => {
    const { runs } = await openPage(page);
    await page.goto("/w/acme/catalog/__new-table?volume=main.raw.landing&path=..%2Fother%2Fx.csv");
    await expect(page.getByRole("alert")).toHaveText(
      "Name a file inside the volume: a path cannot have . or .. parts.",
    );
    await expect(page.getByLabel("Or a file already in the volume")).toHaveValue("../other/x.csv");
    await page.getByRole("button", { name: "Use this file" }).click();
    await expect(page.getByRole("alert")).toBeVisible();
    await page.goto("/w/acme/catalog/__new-table?volume=main.raw.orders&path=x.csv");
    await expect(page.getByRole("alert")).toHaveText("main.raw.orders is not a volume you can use.");
    expect(runs).toHaveLength(0);
  });

  test("a name that is not a volume is refused before anything is sent", async ({ page }) => {
    await openPage(page);
    await page.goto("/w/acme/catalog/__new-table");
    await page.getByLabel("Volume", { exact: true }).fill("main.raw.orders");
    await page.getByLabel("Or a file already in the volume").fill("x.csv");
    await page.getByRole("button", { name: "Use this file" }).click();
    await expect(page.getByRole("alert")).toHaveText("main.raw.orders is not a volume you can use.");
  });
});

test.describe("A metric view's page", () => {
  const PAGE = "/w/acme/catalog/main/sales/sales_metrics";
  const READ = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/mv_sales";
  const withSource = (source: unknown): Overrides => ({
    ...METRIC_VIEW_PAGE,
    [READ]: { json: { ...METRIC_VIEW, details: { ...METRIC_VIEW.details, source } } },
  });

  test("Definition: measures, dimensions, source, filter and YAML", async ({ page }) => {
    await open(page, `${PAGE}?tab=definition`, METRIC_VIEW_PAGE);
    await expect(tabs(page)).toHaveText(["Overview", "Definition", /^Columns/, "Permissions", "Details"]);
    const panel = page.getByRole("region", { name: "Definition", exact: true });
    const measures = panel.getByRole("table", { name: "Measures" }).getByRole("row");
    await expect(measures).toHaveCount(3);
    await expect(measures.nth(1).getByRole("cell")).toHaveText([
      /Revenue\s*column revenue/,
      "sum(amount)",
      "decimal(22,2)",
    ]);
    await expect(measures.nth(2).getByRole("cell")).toHaveText(["order_count", "count(1)", "bigint"]);
    const dimensions = panel.getByRole("table", { name: "Dimensions" }).getByRole("row");
    await expect(dimensions.nth(1).getByRole("cell")).toHaveText([
      /Order month\s*column order_month/,
      "date_trunc('MONTH', order_date)",
      "timestamp",
    ]);
    await expect(panel.getByRole("link", { name: "main.sales.order" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/main/sales/order",
    );
    await expect(panel.getByRole("region", { name: "Filter" })).toContainText("amount > 0");
    await expect(panel.getByRole("region", { name: "Where used" })).toHaveCount(0);
    await panel.getByRole("button", { name: "Help: Source" }).click();
    await expect(page.getByRole("dialog", { name: "Help: Source" })).toContainText(
      "you also need access to read its source",
    );
    await page.keyboard.press("Escape");
    await tab(page, "Overview").click();
    await expect(
      page.getByRole("region", { name: "Connected" }).getByRole("link", { name: "main.sales.order", exact: true }),
    ).toHaveAttribute("href", "/w/acme/catalog/main/sales/order");
    await tab(page, "Definition").click();
    await expect(panel.getByText("version: 1.1")).toBeHidden();
    await panel.getByText("Definition as YAML").click();
    await expect(panel.getByText("version: 1.1")).toBeVisible();
    await axe(page);
    await fitsEverywhere(page, page.getByRole("main"));
  });

  test("Details leaves the definition to its own tab", async ({ page }) => {
    await open(page, `${PAGE}?tab=details`, METRIC_VIEW_PAGE);
    await expect(shownPart(page).locator("dt")).toHaveText([
      "Dimensions",
      "Measures",
      "Specification version",
      "Created",
      "Updated",
    ]);
  });

  test("a source the person may not see is its name, not a link", async ({ page }) => {
    await open(page, `${PAGE}?tab=definition`, withSource({ type: "asset", text: "main.hr.salaries", objects: [] }));
    const source = page.getByRole("region", { name: "Source" });
    await expect(source).toContainText("main.hr.salaries");
    await expect(source.getByRole("link")).toHaveCount(0);
  });

  test("a query source shows its SQL as text, and links what it reads from", async ({ page }) => {
    const text = "SELECT * FROM main.sales.order WHERE note <> '<b>x</b>'";
    await open(
      page,
      `${PAGE}?tab=definition`,
      withSource({ type: "sql", text, objects: METRIC_VIEW.details.source.objects }),
    );
    const source = page.getByRole("region", { name: "Source" });
    await expect(source.locator("pre")).toHaveText(text);
    await expect(source.getByText("Reads from")).toBeVisible();
    await expect(source.getByRole("link")).toHaveText(["main.sales.order"]);
  });

  test("without READ: the counts and what is missing, no Columns tab and no empty tables", async ({ page }) => {
    await open(page, `${PAGE}?tab=definition`, {
      ...METRIC_VIEW_PAGE,
      [READ]: {
        json: {
          ...METRIC_VIEW,
          columns: undefined,
          details: { spec_version: "1.1", dimension_count: 1, measure_count: 2 },
        },
      },
    });
    await expect(tabs(page)).toHaveText(["Overview", "Definition", "Permissions", "Details"]);
    const panel = shownPart(page);
    await expect(panel.getByRole("listitem")).toHaveText(["2 measures", "1 dimension"]);
    await expect(panel).toContainText("You need READ on this metric view to see its definition.");
    await expect(panel.getByRole("table")).toHaveCount(0);
    await axe(page);
  });
});

test.describe("A view's page", () => {
  const PAGE = "/w/acme/catalog/main/sales/daily_totals";
  const region = (page: Page, name: string) => page.getByRole("region", { name, exact: true });

  test("Definition: the SQL of each dialect, Spark's first, and whose access it uses", async ({ page }) => {
    await open(page, `${PAGE}?tab=definition`, VIEW_PAGE);
    await expect(tab(page, "Definition")).toHaveAttribute("aria-current", "page");
    const panel = shownPart(page);
    await expect(panel.getByRole("heading", { level: 2 })).toHaveText(["SQL for Spark", "SQL for duckdb"]);
    await expect(region(page, "SQL for Spark").locator("pre")).toHaveText(VIEW.details.dialects.spark);
    await expect(panel).toContainText("The owner's access");
    await axe(page);
    await fitsEverywhere(page, page.getByRole("main"));
  });

  test("Copy takes the SQL as it is, and says so when the browser refuses", async ({ page }) => {
    await page.addInitScript(() => {
      const w = window as unknown as { copied: string[]; refuse: boolean };
      w.copied = [];
      w.refuse = false;
      Object.defineProperty(navigator, "clipboard", {
        value: {
          writeText: (text: string) =>
            w.refuse ? Promise.reject(new Error("refused")) : Promise.resolve(void w.copied.push(text)),
        },
      });
    });
    await open(page, `${PAGE}?tab=definition`, VIEW_PAGE);
    const sql = region(page, "SQL for Spark");
    await sql.getByRole("button", { name: "Copy SQL for Spark" }).click();
    await expect(sql.getByRole("status")).toHaveText("Copied.");
    expect(await page.evaluate(() => (window as unknown as { copied: string[] }).copied)).toEqual([
      VIEW.details.dialects.spark,
    ]);
    await page.evaluate(() => void ((window as unknown as { refuse: boolean }).refuse = true));
    await sql.getByRole("button", { name: "Copy SQL for Spark" }).click();
    await expect(sql.getByRole("alert")).toContainText("Select the text and copy it.");
  });

  test("Details leaves the definition to its own tab", async ({ page }) => {
    await open(page, `${PAGE}?tab=details`, VIEW_PAGE);
    await expect(shownPart(page).locator("dt")).toHaveText(["Created", "Updated"]);
  });

  test("without READ: which access shows the SQL, and no code", async ({ page }) => {
    await open(page, `${PAGE}?tab=definition`, {
      ...VIEW_PAGE,
      [VIEW_READ]: { json: { ...VIEW, columns: undefined, details: { security: "definer" } } },
    });
    await expect(shownPart(page)).toContainText("You need READ on this view to see its SQL.");
    await expect(shownPart(page).locator("pre")).toHaveCount(0);
    await axe(page);
  });
});

test.describe("A function's page", () => {
  const PAGE = "/w/acme/catalog/main/sales/tax?tab=definition";
  const { language, security, signature } = FUNCTION.details;
  const withDetails = (details: unknown): Overrides => ({
    ...FUNCTION_PAGE,
    [FUNCTION_READ]: { json: { ...FUNCTION, details } },
  });

  test("Definition: what goes in, what comes out, and the code", async ({ page }) => {
    await open(page, PAGE, FUNCTION_PAGE);
    const panel = shownPart(page);
    const inputs = panel.getByRole("table", { name: "Inputs" }).getByRole("row");
    await expect(inputs).toHaveCount(2);
    await expect(inputs.nth(1).getByRole("cell")).toHaveText(["amount", "decimal(12,2)"]);
    await expect(panel.locator("dd").first()).toHaveText("SQL");
    await expect(panel).toContainText("The caller's access");
    await expect(page.getByRole("region", { name: "Code", exact: true }).locator("pre")).toHaveText("amount * 0.21");
    await axe(page);
    await fitsEverywhere(page, page.getByRole("main"));
  });

  test("a person who may run it sees the inputs, and which access shows the code", async ({ page }) => {
    await open(page, PAGE, withDetails({ language, security, signature }));
    await expect(shownPart(page).getByRole("table", { name: "Inputs" })).toBeVisible();
    await expect(shownPart(page)).toContainText("You need MANAGE on this function to see its code.");
  });

  test("a person who may only see it is told which access shows the inputs", async ({ page }) => {
    await open(page, PAGE, withDetails({ language, security }));
    await expect(shownPart(page)).toContainText("You need RUN on this function to see its inputs.");
    await expect(shownPart(page).getByRole("table")).toHaveCount(0);
  });

  test("a signature in a shape the page does not know is shown whole", async ({ page }) => {
    const params = [{ name: "amount", type: "int", default: "1" }];
    await open(page, PAGE, withDetails({ language, security, signature: { params, returns: "int" } }));
    const shown = page.getByRole("region", { name: "Inputs", exact: true }).locator("pre");
    expect(JSON.parse((await shown.textContent()) ?? "")).toEqual({ params });
  });
});

test.describe("a part whose code does not load", () => {
  test("a table's tab says so in its place, without reloading the page, and offers a reload", async ({ page }) => {
    const chunks = await refuseNewChunks(page);
    await open(page, "/w/acme/catalog/main/sales/order", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": {
        json: { items: [{ id: "tbl_order", kind: "table", full_name: "main.sales.order" }] },
      },
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_order": { json: OBJECT_ORDER },
    });
    await expect(tab(page, "Permissions")).toBeVisible();
    chunks.failing = true;
    await tab(page, "Permissions").click();
    await expect(shownPart(page).getByRole("heading", NOT_LOADED)).toBeVisible();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("order");
    expect(chunks.refused).toBeGreaterThan(0);
    chunks.failing = false;
    await shownPart(page).getByRole("button", { name: "Reload" }).click();
    await expect(tab(page, "Permissions")).toBeVisible();
    await expect(page.getByRole("heading", NOT_LOADED)).toHaveCount(0);
  });
});
