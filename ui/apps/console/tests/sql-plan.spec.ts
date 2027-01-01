// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The SQL page's Plan and Messages tabs, and the Query page they lead to.
import { expect, test } from "@playwright/test";
import { NOW } from "./stubs";
import { fitsEverywhere } from "./widths";
import { COLUMNS, statement, open, typeSql } from "./sql-page";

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
  await expect(tabs.getByRole("tab", { name: "Chart" })).toBeFocused();
  expect(queryReads).toHaveLength(0);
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

test("the Chart tab draws the rows read, keeps the columns chosen and fits every screen", async ({ page }) => {
  test.setTimeout(90_000);
  const columns = [
    { name: "region", type: "string" },
    { name: "devices", type: "bigint" },
    { name: "late", type: "bigint" },
  ];
  const rows = [
    ["eu-west", "312", "4"],
    ["us-east", "120", "9"],
  ];
  await open(page, { result: () => ({ json: { columns, rows } }) });
  await typeSql(page, "SELECT region, count(*) FROM samples.fleet.devices GROUP BY region");
  await page.keyboard.press("ControlOrMeta+Enter");
  await page.getByRole("tab", { name: "Chart" }).click();
  const panel = page.getByRole("tabpanel", { name: "Chart" });
  await expect(panel.getByRole("group", { name: /devices by region/ })).toBeVisible();
  await expect(panel).toContainText("312");
  await panel.getByRole("combobox", { name: "Up" }).selectOption("late");
  await expect(panel.getByRole("group", { name: /late by region/ })).toBeVisible();
  await page.getByRole("tab", { name: "Results" }).click();
  await page.getByRole("tab", { name: "Chart" }).click();
  await expect(panel.getByRole("combobox", { name: "Up" })).toHaveValue("late");
  await fitsEverywhere(page, panel);
});

test("a result without a number column says what a chart needs", async ({ page }) => {
  await open(page, { result: () => ({ json: { columns: COLUMNS.slice(0, 2), rows: [["dev-1", "eu-west"]] } }) });
  await typeSql(page, "SELECT device_id, region FROM samples.fleet.devices");
  await page.keyboard.press("ControlOrMeta+Enter");
  await page.getByRole("tab", { name: "Chart" }).click();
  await expect(page.getByRole("tabpanel", { name: "Chart" })).toContainText(
    "A chart needs a number column and one more column.",
  );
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

  // A link without the query's compute and session, such as one from before they were in it, followed inside the app.
  await page.evaluate(() => {
    const link = document.createElement("a");
    link.href = "/w/acme/queries/q-77";
    document.body.append(link);
    link.click();
    link.remove();
  });
  await expect(page).toHaveURL(/\/w\/acme\/queries\/q-77$/);
  const fact = (label: string) =>
    page.locator(".k-facts > div", { has: page.locator("dt", { hasText: label }) }).locator("dd");
  await expect(fact("Data read")).toHaveText("2 KiB");
  await expect(fact("Rows read")).toHaveText("3");
  // Shown from the Plan tab's read alone: any later read of the record is held unanswered.
  expect(reads).toBeGreaterThanOrEqual(1);
});
