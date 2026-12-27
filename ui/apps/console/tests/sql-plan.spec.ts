// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The SQL page's Plan and Messages tabs, and the Query page they lead to.
import { expect, test } from "@playwright/test";
import { NOW } from "./stubs";
import { statement, open, typeSql } from "./sql-page";

test("the Plan tab reads the query record when it opens; Messages lists the steps; arrows move between tabs", async ({
  page,
}) => {
  const queryReads: string[] = [];
  await open(page, {
    state: () =>
      statement("succeeded", {
        row_count: 3,
        elapsed_ms: 1400,
        started_at: NOW,
        finished_at: NOW,
        query_id: "q-77",
      }),
  });
  // The served record (`QueryRecord`): the outcome, no plan (the engine's GetQuery is not served yet).
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q-77", (route) => {
    queryReads.push(route.request().url());
    return route.fulfill({
      json: {
        id: "cmp-2/s-1/q-77",
        phase: "history",
        query_id: "q-77",
        compute_id: "cmp-2",
        session_id: "s-1",
        member_id: "mem-1",
        state: "finished",
        source: "sql_editor",
      },
    });
  });
  await typeSql(page, "SELECT region, count(*) FROM samples.fleet.devices GROUP BY region");
  await page.keyboard.press("ControlOrMeta+Enter");

  const tabs = page.getByRole("tablist", { name: "Result" });
  const results = tabs.getByRole("tab", { name: "Results" });
  await expect(results).toHaveAttribute("aria-selected", "true");
  await expect(page.getByRole("region", { name: "Result rows" }).getByRole("row")).toHaveCount(4);
  expect(queryReads).toHaveLength(0); // nobody opened the plan yet

  await results.focus();
  await page.keyboard.press("ArrowRight");
  await expect(tabs.getByRole("tab", { name: "Plan" })).toBeFocused();
  await expect(page.getByRole("tabpanel", { name: "Plan" })).toBeVisible();
  await expect(page.getByRole("tabpanel", { name: "Plan" })).toContainText("Query plans are not shown here yet.");
  expect(queryReads).toHaveLength(1);

  await page.keyboard.press("End");
  await expect(tabs.getByRole("tab", { name: "Messages" })).toBeFocused();
  const messages = page.getByRole("tabpanel", { name: "Messages" });
  await expect(messages).toContainText("Sent to default.");
  await expect(messages).toContainText("Started running.");
  await expect(messages).toContainText("Finished in 1.4 s.");
  await expect(messages).toContainText("3 rows.");

  await page.keyboard.press("ArrowRight");
  await expect(results).toBeFocused();
  await expect(page.getByRole("region", { name: "Result rows" })).toBeVisible();
});

test("the Query page opens from the record the Plan tab read, as one cached shape", async ({ page }) => {
  const text = "SELECT region, count(*) FROM samples.fleet.devices GROUP BY region";
  const record = {
    id: "cmp-2/s-1/q-77",
    phase: "history",
    query_id: "q-77",
    compute_id: "cmp-2",
    session_id: "s-1",
    member_id: "mem-1",
    state: "finished",
    source: "sql_editor",
    statement_text: text,
    statement_hidden: false,
    reported_by: "platform",
    submitted_at: NOW,
    started_at: NOW,
    ended_at: NOW,
    wall_ns: 1_400_000_000,
    rows_read: 3,
    bytes_scanned: 2048,
  };
  await open(page, {
    state: () =>
      statement("succeeded", { row_count: 3, elapsed_ms: 1400, started_at: NOW, finished_at: NOW, query_id: "q-77" }),
  });
  // The Plan tab's read answers; every later read of the record waits, so the Query page has only the cache.
  let reads = 0;
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q-77", async (route) => {
    if (++reads === 1) return route.fulfill({ json: record });
    await new Promise(() => {});
  });
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries?*", (route) =>
    route.fulfill({ json: { items: [record] } }),
  );
  await typeSql(page, text);
  await page.keyboard.press("ControlOrMeta+Enter");
  await page.getByRole("tablist", { name: "Result" }).getByRole("tab", { name: "Plan" }).click();
  await expect(page.getByRole("tabpanel", { name: "Plan" })).toContainText("Query plans are not shown here yet.");

  await page
    .getByRole("navigation", { name: "Workspace" })
    .getByRole("link", { name: "Activity", exact: true })
    .click();
  const grid = page.getByRole("region", { name: "List of finished queries", exact: true });
  await grid.getByRole("link", { name: text }).click();
  await expect(page).toHaveURL(/\/w\/acme\/queries\/q-77$/);
  await expect(page.getByLabel("What the query took")).toContainText(/Data read\s*2 KiB/);
  await expect(page.getByLabel("What the query took")).toContainText(/Rows read\s*3/);
  // Shown from the Plan tab's read alone: any later read of the record is held unanswered.
  expect(reads).toBeGreaterThanOrEqual(1);
});
