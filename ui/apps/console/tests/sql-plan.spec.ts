// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The SQL page's chart, plan and messages, and the Query page they lead to.
import { expect, test } from "@playwright/test";
import { NOW } from "./stubs";
import { fitsEverywhere } from "./widths";
import { COLUMNS, statement, open, typeSql } from "./sql-page";

test("the plan reads the query record when it opens; Messages lists the steps; Rows leads back", async ({ page }) => {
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

  const rows = page.getByRole("region", { name: "Result rows" });
  await expect(rows.getByRole("row")).toHaveCount(4);
  expect(queryReads).toHaveLength(0); // nobody opened the plan yet

  // By keyboard: the menu takes the focus, Enter chooses.
  await page.getByRole("button", { name: "More actions: Result" }).press("Enter");
  const plan = page.getByRole("menuitem", { name: "Plan" });
  await plan.press("Enter");
  await expect(page.getByRole("region", { name: "Plan" })).toContainText("Query plans are not shown here yet.");
  expect(queryReads).toHaveLength(1);
  await expect(rows).toHaveCount(0);

  await page.getByRole("button", { name: "More actions: Result" }).click();
  await page.getByRole("menuitem", { name: "Messages" }).click();
  const messages = page.getByRole("region", { name: "Messages" });
  await expect(messages).toContainText("Sent to default.");
  await expect(messages).toContainText("Started running.");
  await expect(messages).toContainText("Finished in 1.4 s.");
  await expect(messages).toContainText("3 rows.");

  await page.getByRole("button", { name: "Rows", exact: true }).click();
  await expect(rows).toBeVisible();
});

test("a plan that cannot be read says so and why, in the engine's words or the platform's", async ({ page }) => {
  await open(page, {
    state: () => statement("succeeded", { row_count: 3, started_at: NOW, finished_at: NOW, query_id: "q-77" }),
  });
  let error: Record<string, string> = {
    code: "internal",
    class: "KRISHIV_CATALOG_FAILURE",
    message: "[KRISHIV_CATALOG_FAILURE] The catalog `main` did not answer. It was asked for 10 s.",
    support_id: "sup-1",
  };
  await page.route(
    (url) => url.pathname.endsWith("/queries/q-77"),
    (route) => route.fulfill({ status: 400, json: { error } }),
  );
  await typeSql(page, "SELECT 1");
  await page.keyboard.press("ControlOrMeta+Enter");
  await expect(page.getByRole("region", { name: "Result rows" }).getByRole("row")).toHaveCount(4);
  await page.getByRole("button", { name: "More actions: Result" }).click();
  await page.getByRole("menuitem", { name: "Plan" }).click();
  const alert = page.getByRole("region", { name: "Plan" }).getByRole("alert");
  await expect(alert.getByRole("heading")).toHaveText("The plan could not be read");
  await expect(alert).toContainText("The catalog `main` did not answer. It was asked for 10 s.");
  // The engine said what happened itself: no general advice beside it.
  await expect(alert).not.toContainText("A catalog could not answer");
  await expect(alert.getByText("Error class KRISHIV_CATALOG_FAILURE")).toBeHidden();
  await fitsEverywhere(page, alert);
  await alert.getByText("Details for support").click();
  await expect(alert.getByText("Error class KRISHIV_CATALOG_FAILURE")).toBeVisible();
  await expect(alert.getByText("sup-1")).toBeVisible();

  error = { code: "conflict", class: "conflict", message: "The record is being written. Ask again.", support_id: "s" };
  await alert.getByRole("button", { name: "Try again" }).click();
  await expect(alert).toContainText("The record is being written. Ask again.");
  await expect(alert.getByRole("heading")).toHaveText("The plan could not be read");
  // On a phone it stands clear of the edges of the screen.
  await page.setViewportSize({ width: 390, height: 844 });
  await expect.poll(async () => (await alert.boundingBox())?.x).toBe(16);
});

test("the chart draws the rows read, keeps the columns chosen and fits every screen", async ({ page }) => {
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
  await page.getByRole("button", { name: "Chart" }).click();
  const panel = page.getByRole("region", { name: "Chart" });
  await expect(panel.getByRole("group", { name: /devices by region/ })).toBeVisible();
  await expect(panel).toContainText("312");
  await panel.getByRole("combobox", { name: "Up" }).selectOption("late");
  await expect(panel.getByRole("group", { name: /late by region/ })).toBeVisible();
  await page.getByRole("button", { name: "Chart", pressed: true }).click();
  await page.getByRole("button", { name: "Chart" }).click();
  await expect(panel.getByRole("combobox", { name: "Up" })).toHaveValue("late");
  await fitsEverywhere(page, panel);
});

test("a result without a number column says what a chart needs", async ({ page }) => {
  await open(page, { result: () => ({ json: { columns: COLUMNS.slice(0, 2), rows: [["dev-1", "eu-west"]] } }) });
  await typeSql(page, "SELECT device_id, region FROM samples.fleet.devices");
  await page.keyboard.press("ControlOrMeta+Enter");
  await page.getByRole("button", { name: "Chart" }).click();
  await expect(page.getByRole("region", { name: "Chart" })).toContainText(
    "A chart needs a number column and one more column.",
  );
});

test("the page of a query reads the id anew, not from the record the plan read", async ({ page }) => {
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
  // The plan's read answers with one query; by the next read another session's query has the id.
  let reads = 0;
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q-77", async (route) => {
    const newer = { ...record, id: "cmp-2/s-2/q-77", session_id: "s-2", bytes_scanned: 4096, rows_read: 5 };
    return route.fulfill({ json: ++reads === 1 ? record : newer });
  });
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries?*", (route) =>
    route.fulfill({ json: { items: [record] } }),
  );
  await typeSql(page, text);
  await page.keyboard.press("ControlOrMeta+Enter");
  await page.getByRole("button", { name: "More actions: Result" }).click();
  await page.getByRole("menuitem", { name: "Plan" }).click();
  await expect(page.getByRole("region", { name: "Plan" })).toContainText("Query plans are not shown here yet.");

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
  await expect(fact("Data read")).toHaveText("4 KiB");
  await expect(fact("Rows read")).toHaveText("5");
});
