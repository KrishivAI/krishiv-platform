// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The SQL page on a compute that waits, failed or is stopped.
import { expect, test } from "@playwright/test";
import { COMPUTES, NOW, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";
import { type Json, WS, statement, type Script, open, typeSql } from "./sql-page";

const computesWith = (extra: Json): Overrides => ({
  [`GET ${WS}/computes`]: {
    json: { ...COMPUTES, items: COMPUTES.items.map((c) => (c.name === "default" ? { ...c, ...extra } : c)) },
  },
});

test("a statement that waits for a failed compute says so, with the reason, on every screen", async ({ page }) => {
  test.setTimeout(90_000);
  const lines = Array.from({ length: 12 }, (_, i) => `engine line ${i + 1}: listening on 0.0.0.0:15002`);
  const message = [...lines, `cannot open /var/lib/${"warehouse-".repeat(20)}data`].join("\n");
  await open(
    page,
    { run: () => statement("pending"), state: () => statement("pending", { compute_start_seconds: 20 }) },
    computesWith({ state: "failed", last_failure: { reason: "start_failed", message, at: NOW } }),
  );
  await page.getByRole("button", { name: "Run", exact: true }).click();
  const part = page.locator(".sqlx-res");
  await expect(part.getByRole("status")).toContainText("The compute default failed. The statement still waits for it.");
  await expect(part.getByRole("status")).not.toContainText("engine line");
  await expect(part.locator(".k-badge")).toHaveText("Failed");
  await expect(part.getByText("Starting default")).toHaveCount(0);
  await expect(part.getByRole("progressbar")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Cancel", exact: true })).toBeVisible();
  await fitsEverywhere(page, part);
  // The end of a long reason can be reached on a small screen.
  await page.setViewportSize({ width: 390, height: 844 });
  const why = part.locator(".sqlx-why");
  await expect(why).toContainText("engine line 12");
  await why.evaluate((el) => el.scrollIntoView({ block: "end" }));
  await expect.poll(() => why.evaluate((el) => el.getBoundingClientRect().bottom <= window.innerHeight + 1)).toBe(true);
});

test("a statement whose compute cannot start yet says what it waits for, on every screen", async ({ page }) => {
  const message = "the backend is unavailable: port_range_exhausted";
  // The list as read before the run: the compute is stopped, and only a later read knows why it waits.
  const answers = computesWith({ state: "stopped" });
  await open(
    page,
    { run: () => statement("pending"), state: () => statement("pending", { compute_start_seconds: 20 }) },
    answers,
  );
  await page.getByRole("button", { name: "Run", exact: true }).click();
  const part = page.locator(".sqlx-res");
  await expect(part.getByRole("status")).toContainText("Starting default, about 20 s");
  Object.assign(
    answers,
    computesWith({ state: "starting", start_waiting: { reason: "backend_unavailable", message, since: NOW } }),
  );
  await expect(part.getByRole("status")).toContainText(
    "Starting default. This server already runs as many computes as it can. Stop another one.",
  );
  await expect(page.getByRole("button", { name: "Cancel", exact: true })).toBeVisible();
  await fitsEverywhere(page, part);
});

test("a statement whose compute restarts after a failure says so and keeps its progress bar", async ({ page }) => {
  await open(
    page,
    { run: () => statement("pending"), state: () => statement("pending") },
    computesWith({ state: "failed_restarting", last_failure: { reason: "crashed", message: null, at: NOW } }),
  );
  await page.getByRole("button", { name: "Run", exact: true }).click();
  const part = page.locator(".sqlx-res");
  await expect(part.getByRole("status")).toContainText("The compute default failed and is restarting.");
  await expect(part.getByText("Reason: crashed")).toBeVisible();
  await expect(part.getByRole("progressbar")).toBeVisible();
});

const COMPUTES_ROUTE = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes";

const START_ROUTE = "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/default:start";

const crashed = (privileges: string[]) => ({
  json: {
    items: COMPUTES.items
      .filter((c) => c.name === "default")
      .map((c) => ({ ...c, state: "failed", start_refusal: "crash_loop", privileges })),
  },
});
/** The first run is refused; a repeat with the same key answers the stored statement, which failed. */

const STOPPED_REFUSAL = {
  status: 409,
  json: {
    error: {
      code: "not_ready",
      class: "KRISHIV_COMPUTE_STOPPED",
      message: "KRISHIV_COMPUTE_STOPPED: crash_loop",
      support_id: "req_1",
    },
  },
};

const STOPPED_FAILURE = () =>
  statement("failed", {
    error: { class: "KRISHIV_COMPUTE_STOPPED", message: "The statement did not run: crash_loop" },
  });

test("a query on a compute that crashed repeatedly says so; Start starts it and runs the query again", async ({
  page,
}) => {
  const script: Script = { refuse: STOPPED_REFUSAL };
  const calls = await open(page, script, {
    [COMPUTES_ROUTE]: crashed(["USE", "RUN"]),
    [START_ROUTE]: { status: 202, json: { id: "op-1", state: "running" } },
  });
  await typeSql(page, "SELECT 1");
  await page.getByRole("button", { name: "Run", exact: true }).click();
  const alert = page.getByRole("alert");
  await expect(alert.getByRole("heading")).toHaveText("The query did not run: default is stopped");
  await expect(alert).toContainText("It failed several times in a row.");
  delete script.refuse;
  // The query that did not run is sent again, not what the editor holds now.
  await typeSql(page, "SELECT 2");
  const started = page.waitForRequest((r) => r.method() === "POST" && r.url().endsWith("/computes/default:start"));
  await alert.getByRole("button", { name: "Start default and run again" }).click();
  await started;
  await expect(page.getByRole("region", { name: "Result rows" })).toBeVisible();
  const posts = calls.filter((c) => c.method === "POST");
  expect(posts.map((c) => c.body?.text)).toEqual(["SELECT 1", "SELECT 1"]);
});

test("a start that fails from the SQL page says why and sends no query", async ({ page }) => {
  const calls = await open(
    page,
    { run: STOPPED_FAILURE, state: STOPPED_FAILURE },
    {
      [COMPUTES_ROUTE]: crashed(["USE", "RUN"]),
      [START_ROUTE]: {
        status: 409,
        json: { error: { code: "not_ready", message: "The install's budget is used.", support_id: "req_1" } },
      },
    },
  );
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await page.getByRole("button", { name: "Start default and run again" }).click();
  await expect(page.getByText("default did not start. The install's budget is used.")).toBeVisible();
  expect(calls.filter((c) => c.method === "POST")).toHaveLength(1);
});

test("without the right to start, a stopped compute's refusal has no Start", async ({ page }) => {
  await open(page, { refuse: STOPPED_REFUSAL }, { [COMPUTES_ROUTE]: crashed(["USE"]) });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("KRISHIV_COMPUTE_STOPPED");
  await expect(page.getByRole("button", { name: /^Start default/ })).toHaveCount(0);
});
