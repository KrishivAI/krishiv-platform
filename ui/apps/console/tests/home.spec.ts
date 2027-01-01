// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Home: what needs the person, what to continue and what runs now, each only when it has rows, and the first steps
// until they are done.
import { expect, test } from "@playwright/test";
import { ALERTS, LATE_PAGE } from "./alerts-stubs";
import { CAPABILITIES, fullRun, HOME, NOW, stubApi, WORKSPACE } from "./stubs";

const at = (path: string) => `GET /api/v1/w/${WORKSPACE.id}/${path}`;
const FAILS = { status: 500, json: { error: { code: "internal", message: "x" } } };
const EMPTY = { json: { items: [] } };
const QUIET = { ...HOME, recent: [], failed_runs: [] };
const steps = (done: boolean) => ({
  ...HOME.first_steps,
  steps: HOME.first_steps.steps.map((s) => ({ ...s, at: done ? NOW : null })),
});

test.beforeEach(async ({ page }) => page.clock.setFixedTime(new Date(NOW)));

test("a first visit offers the sample data, a connection and an agent, and one main button", async ({ page }) => {
  await stubApi(page, {
    [at("home")]: { json: { ...QUIET, first_steps: steps(false) } },
    [at("queries")]: EMPTY,
    [at("me/capabilities")]: {
      json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, connection: ["CREATE"], query: ["CREATE"] } },
    },
  });
  await page.goto("/w/acme");
  const main = page.getByRole("main");
  await expect(main.getByRole("heading", { level: 1 })).toHaveText("Good afternoon, Asha");
  const start = main.getByRole("region", { name: "Get started" });
  await expect(start.getByRole("button", { name: "Load sample data" })).toBeVisible();
  await expect(start.getByRole("link", { name: "Connect a database" })).toHaveAttribute(
    "href",
    "/w/acme/catalog/__connect",
  );
  // A long address scrolls inside its box, so the keyboard must reach it.
  const box = start.locator("pre").and(page.getByRole("region", { name: "Connect an agent" }));
  await expect(box).toHaveText(/^http.*\/w\/acme\/mcp$/);
  await box.focus();
  await expect(box).toBeFocused();
  await expect(main.getByText("Done", { exact: true })).toHaveCount(0);
  await expect(main.locator(".k-btn--primary")).toHaveCount(1);
  await expect(main.getByRole("link", { name: "New query" })).toHaveAttribute("href", "/w/acme/sql");
  await expect(main.getByRole("link", { name: "Load data" })).toHaveAttribute("href", "/w/acme/catalog/__new-table");
  for (const name of ["Needs attention", "Continue", "Running now"]) {
    await expect(main.getByRole("heading", { name })).toHaveCount(0);
  }
});

test("a returning person sees what fires, what failed, what to continue and what runs", async ({ page }) => {
  const failed = { kind: "run" as const, id: "run_212", state: "failed", at: "2026-11-28T16:00:00Z" };
  const stubs = await stubApi(page, {
    [at("home")]: { json: { ...HOME, failed_runs: [failed] } },
    [at("alerts")]: { json: { items: ALERTS } },
    [at("me/capabilities")]: { json: { ...CAPABILITIES, pages: [...CAPABILITIES.pages, "alerts"] } },
  });
  await page.goto("/w/acme");
  const main = page.getByRole("main");
  const attention = main.getByRole("region", { name: "Needs attention" }).getByRole("row");
  await expect(attention).toHaveCount(3);
  await expect(attention.nth(1).getByRole("link", { name: "Alert: late_orders", exact: true })).toHaveAttribute(
    "href",
    LATE_PAGE,
  );
  await expect(attention.nth(1).getByRole("link", { name: "Open alert: Alert: late_orders" })).toHaveAttribute(
    "href",
    LATE_PAGE,
  );
  await expect(attention.nth(1)).toContainText("the highest value of late is above 100");
  await expect(attention.nth(1)).toContainText("1 hour ago");
  await expect(
    attention.nth(2).getByRole("link", { name: "Job run: daily_device_stats", exact: true }),
  ).toHaveAttribute("href", "/w/acme/jobs/job_daily_device_stats/runs/run_212");
  await expect(attention.nth(2)).toContainText("Failed");
  // The query that still runs is in the panel beside it, not in both.
  const recent = main.getByRole("region", { name: "Continue" }).getByRole("row");
  await expect(recent).toHaveCount(4);
  await expect(recent.nth(1)).toContainText("2 minutes ago");
  const running = main.getByRole("region", { name: "Running now" });
  await expect(running.getByRole("link", { name: /^SELECT region, percentile/ })).toHaveAttribute(
    "href",
    /^\/w\/acme\/queries\/./,
  );
  await expect(running.getByRole("link", { name: "All queries" })).toHaveAttribute("href", "/w/acme/queries");
  // An agent's sign-in is the one step the server knows as done; a connection needs a right this person lacks.
  await expect(main.getByText("Done", { exact: true })).toHaveCount(1);
  await expect(main.getByRole("link", { name: "Connect a database" })).toHaveCount(0);
  const reads = stubs.sent.map((s) => new URL(s.request.url()));
  expect(reads.find((u) => u.pathname.endsWith("/alerts"))?.searchParams.get("created_by")).toBe("me");
  expect(reads.find((u) => u.pathname.endsWith("/queries"))?.searchParams.get("person")).toBe("m-1");
});

test("a run that runs is named by its job and says for how long", async ({ page }) => {
  const run = fullRun(300, "running", { started_at: "2026-11-28T17:39:00Z", ended_at: null });
  await stubApi(page, { [at("runs")]: { json: { items: [run] } } });
  await page.goto("/w/acme");
  const row = page.getByRole("region", { name: "Running now" }).getByRole("row", { name: /daily_device_stats/ });
  await expect(row.getByRole("link")).toHaveAttribute("href", "/w/acme/jobs/job_daily_device_stats/runs/run_300");
  await expect(row).toContainText("Running");
  await expect(row).toContainText(/2\smin/);
});

test("nothing to show and every step done leaves one line", async ({ page }) => {
  await stubApi(page, {
    [at("home")]: { json: { ...QUIET, first_steps: steps(true) } },
    [at("queries")]: EMPTY,
    [at("catalogs")]: { json: { items: [{ name: "samples", kind: "managed" }] } },
    [at("lookup")]: { json: {} },
  });
  await page.goto("/w/acme");
  const main = page.getByRole("main");
  await expect(main.getByText("Nothing needs you, and nothing is running.")).toBeVisible();
  await expect(main.getByRole("region")).toHaveCount(0);
});

test("the page says nothing runs only after every list has answered", async ({ page }) => {
  await stubApi(page, {
    [at("home")]: { json: { ...QUIET, first_steps: steps(true) } },
    [at("queries")]: EMPTY,
    [at("catalogs")]: { json: { items: [{ name: "samples", kind: "managed" }] } },
    [at("lookup")]: { json: {} },
  });
  let answer = () => {};
  const held = new Promise<void>((done) => (answer = done));
  await page.route(/\/api\/v1\/w\/[^/]+\/runs\?/, async (route) => {
    await held;
    await route.fallback();
  });
  const asked = page.waitForRequest(/\/runs\?/);
  const home = page.waitForResponse(/\/api\/v1\/w\/[^/]+\/home$/);
  await page.goto("/w/acme");
  await Promise.all([asked, home]);
  const nothing = page.getByRole("main").getByText("Nothing needs you, and nothing is running.");
  await page.waitForTimeout(500);
  await expect(nothing).toHaveCount(0);
  answer();
  await expect(nothing).toBeVisible();
});

test("a query list that cannot be read says so and leaves the recent work without names", async ({ page }) => {
  await stubApi(page, { [at("queries")]: FAILS });
  await page.goto("/w/acme");
  const main = page.getByRole("main");
  // The console reads twice more, 1 s and 2 s later, before it says so.
  await expect(main.getByRole("alert")).toHaveCount(1, { timeout: 10_000 });
  const recent = main.getByRole("region", { name: "Continue" }).getByRole("row");
  await expect(recent).toHaveCount(5);
  await expect(recent.nth(1)).toContainText("Query");
  await expect(main.getByText("Nothing needs you, and nothing is running.")).toHaveCount(0);
});

test("a person who cannot be read is an error, not an empty Home", async ({ page }) => {
  await stubApi(page, {
    "GET /api/v1/me": FAILS,
    [at("home")]: { json: { ...QUIET, first_steps: steps(true) } },
    [at("queries")]: EMPTY,
    [at("catalogs")]: { json: { items: [{ name: "samples", kind: "managed" }] } },
    [at("lookup")]: { json: {} },
  });
  await page.goto("/w/acme");
  // The console reads twice more, 1 s and 2 s later, before it says so.
  await expect(page.getByRole("main").getByRole("alert")).toBeVisible({ timeout: 10_000 });
  await expect(page.getByText("Nothing needs you, and nothing is running.")).toHaveCount(0);
});

test("Home that cannot be read says so and still offers the start", async ({ page }) => {
  await stubApi(page, { [at("home")]: FAILS });
  await page.goto("/w/acme");
  const main = page.getByRole("main");
  // The console reads twice more, 1 s and 2 s later, before it says so.
  await expect(main.getByRole("alert")).toBeVisible({ timeout: 10_000 });
  await expect(main.getByRole("button", { name: "Load sample data" })).toBeVisible();
});
