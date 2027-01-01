// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The SQL page: running, selecting, cancelling and typing in the editor.
import { expect, test } from "@playwright/test";
import { fitsEverywhere } from "./widths";
import { CAPABILITIES_CREATE_COMPUTE, COMPUTES } from "./stubs";
import { statement, type Script, open, typeSql, gate, WS } from "./sql-page";

test("a query runs on the picked compute and its rows show in the grid", async ({ page }) => {
  const calls = await open(page);
  await expect(
    page.getByRole("toolbar", { name: "Query actions" }).getByRole("button", { name: /default/ }),
  ).toBeVisible();
  await typeSql(page, "SELECT * FROM samples.fleet.devices");
  await page.keyboard.press("ControlOrMeta+Enter");

  const grid = page.getByRole("region", { name: "Result rows" });
  await expect(grid.getByRole("row")).toHaveCount(4);
  await expect(grid.getByRole("columnheader")).toHaveText(["device_id", "region", "late_readings"]);
  await expect(grid.getByRole("row").nth(3).getByRole("cell")).toHaveText([
    "dev-03302",
    "ap-south",
    "9,223,372,036,854,775,807",
  ]);
  await expect(grid.getByRole("row").nth(2).getByRole("cell").nth(1)).toHaveText("null");
  await expect(page.getByText("3 rows in 1.4 s")).toBeVisible();

  const run = calls.find((c) => c.method === "POST");
  expect(run?.body).toEqual({ text: "SELECT * FROM samples.fleet.devices", compute: "default", wait_timeout: 0 });
  expect(run?.headers["idempotency-key"]).toMatch(/^[0-9a-f-]{36}$/);
  const read = calls.find((c) => c.path.startsWith("/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-1/result"));
  expect(read?.headers["accept"]).toBe("application/json");
});

test("with text selected, Run sends only the selection", async ({ page }) => {
  const calls = await open(page);
  await typeSql(page, "SELECT 1;\nSELECT 2");
  await page.keyboard.press("Shift+Home");
  const runButton = page.getByRole("button", { name: "Run selection" });
  await expect(runButton).toBeVisible();
  await runButton.click();
  await expect(page.getByRole("region", { name: "Result rows" })).toBeVisible();
  expect(calls.find((c) => c.method === "POST")?.body?.text).toBe("SELECT 2");
});

test("a statement that a budget stopped names the budget and its month", async ({ page }) => {
  await open(page, {
    state: () => statement("cancelled", { stopped_by_budget: { name: "Whole workspace", month: "2026-12" } }),
  });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByText('Stopped: the budget "Whole workspace" is used up for December 2026.')).toBeVisible();
  await expect(page.getByText("The statement was cancelled before it finished.")).toHaveCount(0);
});

test("Cancel reaches the API within 1 s and the run ends cancelled", async ({ page }) => {
  let state = statement("running", { stage: "Reading samples.fleet.readings" });
  const calls = await open(page, {
    state: () => state,
    cancel: () => (state = statement("cancelled")),
  });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByRole("status").getByText("Reading samples.fleet.readings")).toBeVisible();
  const cancel = page.getByRole("button", { name: "Cancel" });
  const clicked = Date.now();
  await cancel.click();
  await expect(page.locator(".sqlx-strip").getByRole("status")).toHaveText("Cancelled");
  const sent = calls.find((c) => c.path.endsWith(":cancel"));
  expect(sent).toBeDefined();
  expect((sent?.at ?? Infinity) - clicked).toBeLessThan(1000);
  await expect(page.getByRole("button", { name: "Run", exact: true })).toBeEnabled();
});

test("a starting compute is named with its start time", async ({ page }) => {
  await open(page, { state: () => statement("pending", { compute_start_seconds: 20 }) });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByRole("status").getByText("Starting default, about 20 s")).toBeVisible();
});

test("Cancel while a run is being sent cancels that run once it has an id, not the last one", async ({ page }) => {
  let n = 0;
  const script: Script = {
    run: () => statement("running", { id: `st-${++n}` }),
    state: () => statement("succeeded", { row_count: 3 }),
  };
  const calls = await open(page, script);
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByRole("region", { name: "Result rows" })).toBeVisible();
  const g = gate();
  script.holdRun = g.held;
  script.state = () => statement("running", { id: "st-2" });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  // On its way: cancelled before that, it would not be sent at all.
  await expect.poll(() => calls.filter((c) => c.path.endsWith("/statements") && c.method === "POST").length).toBe(2);
  const cancel = page.getByRole("button", { name: /^Cancel/ });
  await cancel.click();
  await expect(cancel).toBeDisabled(); // "Cancelling…" until the run's id arrives and its cancel answers
  await page.waitForTimeout(300);
  expect(calls.filter((c) => c.path.endsWith(":cancel"))).toEqual([]);
  g.open();
  await expect
    .poll(() => calls.filter((c) => c.path.endsWith(":cancel")).map((c) => c.path))
    .toEqual(["/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-2:cancel"]);
});

test("Cancel before a run was sent sends nothing", async ({ page }) => {
  const calls = await open(page, {});
  const g = gate();
  let asked = 0;
  await page.route(
    (url) => url.pathname === "/api/v1/me",
    async (route) => {
      asked++;
      await g.held;
      return route.fallback();
    },
  );
  const run = page.getByRole("button", { name: "Run", exact: true });
  await run.click();
  await expect.poll(() => asked).toBe(1);
  await page.getByRole("button", { name: /^Cancel/ }).click();
  g.open();
  await expect(run).toBeEnabled();
  expect(calls.filter((c) => c.method === "POST")).toEqual([]);
  await run.click();
  await expect(page.getByRole("region", { name: "Result rows" })).toBeVisible();
});

test("a statement without rows says it is done", async ({ page }) => {
  await open(page, {
    state: () => statement("succeeded", { statement_kind: "command", elapsed_ms: 220 }),
  });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.locator(".sqlx-strip").getByRole("status")).toHaveText("Done in 220 ms");
  await expect(page.locator(".sqlx-strip")).not.toContainText("credit");
});

test("a statement without rows says what it cost", async ({ page }) => {
  await open(page, {
    state: () => statement("succeeded", { statement_kind: "command", elapsed_ms: 220, credits: 0.25 }),
  });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.locator(".sqlx-strip")).toContainText("0.25 credits");
});

test("without a compute the editor is read-only and there is no Run", async ({ page }) => {
  await open(page, {}, { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes": { json: { items: [] } } });
  await expect(page.getByRole("heading", { name: "No compute to run on" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Run", exact: true })).toHaveCount(0);
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toHaveAttribute("aria-readonly", "true");
  await expect(page.getByText("You can read SQL here, but not run it. Ask an admin for a compute.")).toBeVisible();
  await expect(page.getByRole("link", { name: "New compute" })).toHaveCount(0);
});

test("without a compute, a person who may add one is taken to the page that does", async ({ page }) => {
  await open(
    page,
    {},
    {
      [`GET ${WS}/computes`]: { json: { items: [] } },
      [`GET ${WS}/me/capabilities`]: { json: CAPABILITIES_CREATE_COMPUTE },
    },
  );
  await expect(page.getByText("SQL runs on a compute. Add one to start.")).toBeVisible();
  await page.getByRole("main").getByRole("link", { name: "New compute" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/computes/);
  await expect(page.getByRole("heading", { name: "New compute" })).toBeVisible();
});

test("with no text there is nothing to run, and the last error goes", async ({ page }) => {
  const error = { class: "UNRESOLVED_COLUMN", sqlstate: "42703", message: "There is no column rgn." };
  const calls = await open(page, { state: () => statement("failed", { error }) });
  const run = page.getByRole("button", { name: "Run", exact: true });
  await run.click();
  await expect(page.getByRole("alert")).toContainText("There is no column rgn.");
  await page.getByRole("textbox", { name: "SQL statement" }).click();
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.press("Delete");
  await expect(run).toBeDisabled();
  await expect(page.getByRole("alert")).toHaveCount(0);
  await page.keyboard.press("ControlOrMeta+Enter");
  await page.keyboard.insertText("  ");
  await expect(run).toBeDisabled();
  await page.keyboard.insertText("SELECT 1");
  await expect(run).toBeEnabled();
  expect(calls.filter((c) => c.method === "POST")).toHaveLength(1);
});

test("the picked compute runs the query, and is still picked on the next visit", async ({ page }) => {
  const calls = await open(page);
  const bar = page.getByRole("toolbar", { name: "Query actions" });
  await bar.getByRole("button", { name: /default/ }).click();
  await page.getByRole("menuitemradio", { name: /etl-m/ }).click();
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect.poll(() => calls.find((c) => c.method === "POST")?.body?.compute).toBe("etl-m");
  await page.reload();
  await expect(bar.getByRole("button", { name: /etl-m/ })).toBeVisible();
  expect(COMPUTES.items.some((c) => c.name === "etl-m")).toBe(true);
});

test("typing over a selection of several lines breaks no policy and keeps the text right", async ({ page }) => {
  const violations: string[] = [];
  page.on("console", (m) => {
    if (m.text().includes("Content Security Policy")) violations.push(m.text());
  });
  await open(page);
  await typeSql(page, "SELECT 1\nFROM t\nWHERE x");
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.type("y");
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toHaveText("y");
  await page.keyboard.press("Enter");
  await page.keyboard.type("b");
  await page.keyboard.press("Shift+ArrowUp");
  await page.keyboard.type("z");
  // Shift+Up from the end of "b" selects from the end of "y": the line break and "b" give way to "z".
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toHaveText("yz");
  expect(violations).toEqual([]);
});

test("a query tag is sent with the run, and a blank one is not", async ({ page }) => {
  const calls = await open(page);
  const toolbar = page.getByRole("toolbar", { name: "Query actions" });
  const run = toolbar.getByRole("button", { name: /^Run/ });
  await typeSql(page, "SELECT 1");
  await page.getByRole("button", { name: "More actions: New query" }).click();
  await page.getByRole("menuitem", { name: "Query tag" }).click();
  await page.getByRole("textbox", { name: "Query tag" }).fill(" nightly ");
  await fitsEverywhere(page, toolbar);
  await run.click();
  await expect(page.getByText("3 rows in 1.4 s")).toBeVisible();
  await page.getByRole("textbox", { name: "Query tag" }).fill("  ");
  await run.click();
  await expect.poll(() => calls.filter((c) => c.method === "POST").length).toBe(2);
  expect(calls.filter((c) => c.method === "POST").map((c) => c.body)).toEqual([
    { text: "SELECT 1", compute: "default", wait_timeout: 0, query_tag: "nightly" },
    { text: "SELECT 1", compute: "default", wait_timeout: 0 },
  ]);
});
