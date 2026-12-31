// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A table's History and Health tabs.
import { expect, test, type Page } from "@playwright/test";
import { publicId } from "../src/lib/api/public-id.ts";
import { WS_MEMBERS } from "./stubs";
import { HEALTH, TABLE_HEALTH, TABLE_HEALTH_API } from "./table-health";
import { open, at, fromMenu, tab, factOf, ORDER_PAGE, LOOKUP, COMMITS, COMMITTER } from "./catalog-page";

const commitsOf = (page: Page) => page.getByRole("list", { name: "History" }).getByRole("listitem");

test.describe("Catalog explorer and object pages", () => {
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

  test("History: commits newest first; restore shows the format's statement before it runs", async ({
    page,
    context,
  }) => {
    await context.grantPermissions(["clipboard-read", "clipboard-write"]);
    const stubs = await open(page, ORDER_PAGE, {
      ...LOOKUP,
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/tables/tbl_order/commits": { json: COMMITS },
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/tables/tbl_order/stats": {
        // What this one changed is not known.
        json: { items: [stat(12, { added_records: null, deleted_records: null })] },
      },
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/members": {
        json: {
          items: WS_MEMBERS.items.map((x) => (x.name === "Asha Rao" ? { ...x, id: publicId("usr", COMMITTER) } : x)),
        },
      },
    });
    await tab(page, "History").click();
    await expect(page).toHaveURL(/\?tab=history$/);
    const items = commitsOf(page);
    await expect(items).toHaveCount(2);
    // What the table holds now is not restored; who made it is said by name.
    await expect(items.first()).toContainText("Rows changed");
    await expect(items.first()).toContainText(/, by Asha Rao/);
    await expect(items.first()).toContainText("Now");
    await expect(items.first().getByRole("button")).toHaveCount(0);
    await expect(items.nth(1)).toContainText("Table changed");
    // The platform's own work has no person.
    await expect(items.nth(1)).toContainText(/, by the platform/);
    await items.nth(1).getByRole("button", { name: "Restore…" }).click();
    const dialog = page.getByRole("dialog", { name: "Restore main.sales.order to snapshot 9223372036854774900" });
    await expect(dialog).toContainText("RESTORE TABLE main.sales.order TO VERSION AS OF 9223372036854774900");
    await dialog.getByRole("button", { name: "Copy statement" }).click();
    await expect(page.getByRole("status").filter({ hasText: "Statement copied." })).toBeVisible();
    expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(
      "RESTORE TABLE main.sales.order TO VERSION AS OF 9223372036854774900",
    );
    // The console runs nothing itself (whether the caller may share is a question asked with a POST).
    expect(stubs.sent.filter((s) => s.method !== "GET" && !s.path.endsWith("/access:explain"))).toEqual([]);
  });

  const TABLE_API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/tables/tbl_order";

  const historyWith = (stats: object) => ({
    ...LOOKUP,
    [`GET ${TABLE_API}/commits`]: { json: COMMITS },
    [`GET ${TABLE_API}/stats`]: stats,
  });

  test("History: a commit of a branch is not what the table holds now", async ({ page }) => {
    const [branch, main] = COMMITS.items;
    await open(page, ORDER_PAGE, historyWith({ json: { items: [stat(main!.id)] } }));
    await tab(page, "History").click();
    const items = commitsOf(page);
    await expect(items.nth(1)).toContainText("Now");
    await expect(items.first()).not.toContainText("Now");
    expect(branch!.id).toBeGreaterThan(main!.id);
  });

  test("History: the trend of the rows, what each commit changed, and rows and size in the details", async ({
    page,
  }) => {
    const items = [stat(12, { operation: "replace", added_records: 0, deleted_records: 0 }), stat(11)];
    const [compacted, ...before] = COMMITS.items;
    await open(page, `${ORDER_PAGE}?tab=history`, {
      ...historyWith({ json: { items } }),
      [`GET ${TABLE_API}/commits`]: { json: { items: [{ ...compacted, operation: "replace" }, ...before] } },
    });
    const facts = page.getByRole("region", { name: "Rows over time" });
    const commits = commitsOf(page);
    await expect(facts.locator(".db-plot svg")).toBeVisible();
    await expect(facts.getByText("A gap is a commit")).toHaveCount(0);
    await expect(commits.nth(1)).toContainText("1,500 rows written");
    await expect(commits.nth(1)).toContainText("1 row removed or rewritten");
    await expect(commits.first()).toContainText("Files rewritten");
    // How many rows there are now is in the head, and both figures are in the details.
    await expect(page.locator(".k-page-head")).toContainText("1.2 million rows.");
    await fromMenu(page, "Details");
    await expect(factOf(page, "Rows")).toHaveText("1,200,000");
    await expect(factOf(page, "Size")).toHaveText("2.4 MiB");
  });

  test("History: a row count that is not known says why, and never shows the recorded total", async ({ page }) => {
    const items = [stat(12, { total_position_deletes: 4, total_bytes: null }), stat(11, { moved: "rollback" })];
    await open(page, `${ORDER_PAGE}?tab=history`, historyWith({ json: { items } }));
    const facts = page.getByRole("region", { name: "Rows over time" });
    await expect(facts.getByText("A gap is a commit whose row count is not known.")).toBeVisible();
    await expect(commitsOf(page).filter({ hasText: "Rolled back to this snapshot" })).toHaveCount(1);
    await expect(page.locator(".k-page-head")).not.toContainText("rows");
    await fromMenu(page, "Details");
    await expect(factOf(page, "Rows")).toHaveText("Unknown");
    await expect(factOf(page, "Size")).toHaveText("Unknown");
    await page.getByRole("button", { name: "Help: Rows" }).click();
    await expect(page.getByRole("dialog", { name: "Help: Rows" })).toContainText("Unknown: the table has delete files");
  });

  test("History: without the right to the numbers, the commits still list", async ({ page }) => {
    const error = { error: { code: "KRISHIV_FORBIDDEN", class: "forbidden", message: "READ is needed on the table" } };
    await open(page, `${ORDER_PAGE}?tab=history`, historyWith({ status: 403, json: error }));
    await expect(page.getByRole("region", { name: "Rows over time" })).toContainText("READ is needed on the table");
    await expect(commitsOf(page)).toHaveCount(2);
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

  test("Health: it opens from the menu with the keyboard and keeps its address", async ({ page }) => {
    await open(page, `${ORDER_PAGE}?tab=history`, healthWith({}));
    await page.getByRole("button", { name: "More actions: main.sales.order" }).focus();
    await page.keyboard.press("Enter");
    await page.getByRole("menuitem", { name: "Health" }).focus();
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
    const facts = page.getByRole("region", { name: "Rows over time" });
    // The commit without a row in the statistics is listed, with no counts.
    const second = commitsOf(page).nth(1);
    await expect(second).toContainText("Table changed");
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
    await expect(page.locator(".k-page-head")).toContainText("1.2 million rows.");
    fail = false;
    await facts.getByRole("button", { name: "Try again" }).click();
    await expect(second).toContainText("88 rows written");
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
    await expect(commitsOf(page).filter({ hasText: "77 rows written" })).toHaveCount(1);
  });
});
