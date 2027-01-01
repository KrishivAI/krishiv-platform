// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Jobs against the server's `GET …/jobs` shapes, its `failing=` filter and `GET …/jobs/fires`,
// with the last 10 runs the console proposes: the task "find jobs failing twice this week" and the states (none yet,
// none failing, paused).
import { expect, test, type Page } from "@playwright/test";
import {
  CAPABILITIES,
  CAPABILITIES_CREATE_JOB,
  DAILY,
  fullRun,
  job,
  JOBS,
  JOB_RUNS,
  ME,
  NOW,
  RUN_212_TASKS,
  stubApi,
  type Overrides,
} from "./stubs";
import { BACKFILL_SERVED, REPLAY_SERVED } from "../src/lib/jobs/served";
import { fitsEverywhere } from "./widths";

const WS = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const RUN_PAGE = "/w/acme/jobs/daily_device_stats/runs/run_212";
const ASHA = { kind: "person", id: "usr_asha", name: "Asha Rao" };

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

for (const [who, verbs] of [
  ["without the right", { job: [] }],
  ["in a release without jobs", {}],
] as const) {
  test(`${who} the list has no "New"`, async ({ page }) => {
    await open(page, "/w/acme/jobs", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
        json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, ...verbs } },
      },
    });
    await expect(page.getByRole("list", { name: "List of jobs" })).toBeVisible();
    await expect(page.getByRole("link", { name: "New", exact: true })).toHaveCount(0);
  });
}

test("jobs with their last runs; find the ones failing this week", async ({ page }) => {
  const stubs = await open(page, "/w/acme/jobs");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Jobs");
  const grid = page.getByRole("list", { name: "List of jobs" });
  const daily = grid.getByRole("listitem").filter({ hasText: "daily_device_stats" });
  await expect(daily).toContainText("Last 3 runs, newest first: Failed, Failed, Succeeded");
  await expect(daily).toContainText(/Failed yesterday at \d\d:\d\d/);
  await expect(daily).toContainText(/Next Sun 02:00/);
  await expect(daily.locator(".jb-bar")).toHaveCount(3);
  await expect(daily.locator(".jb-bar--err")).toHaveCount(2);
  // A job that has not run has no bars.
  const paused = grid.getByRole("listitem").filter({ hasText: "weekly_export" });
  await expect(paused).toContainText("Paused");
  await expect(paused).not.toContainText("Next");
  await expect(paused.locator(".jb-bar")).toHaveCount(0);
  await expect(page.getByLabel("Last run failed")).toHaveCount(0);

  // The address other pages link to keeps its filter, and the filter shows while it is set.
  await page.goto("/w/acme/jobs?failing=1");
  await expect(page.getByLabel("Last run failed")).toBeChecked();
  await expect(grid.getByRole("listitem")).toHaveCount(1);
  await expect(grid).toContainText("daily_device_stats");
  await expect(grid).not.toContainText("orders_rollup");
  expect(
    stubs.sent.some(
      (s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs" && s.request.url().includes("failing=true"),
    ),
  ).toBe(true);
  await page.getByLabel("Last run failed").click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs$/);
  await expect(grid).toContainText("orders_rollup");
});

test("Only mine: the jobs this person owns; the address keeps it", async ({ page }) => {
  await open(page, "/w/acme/jobs");
  const list = page.getByRole("list", { name: "List of jobs" });
  await expect(list).toContainText("weekly_export"); // Priya's
  await page.getByLabel("Only mine").check();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\?mine=1$/);
  await expect(list).not.toContainText("weekly_export");
  await expect(list).toContainText("daily_device_stats");
  await page.reload();
  await expect(page.getByLabel("Only mine")).toBeChecked();
  await expect(list).toContainText("daily_device_stats");
  await expect(list).not.toContainText("weekly_export");
});

test("a schedule with no fire in the 31 days the server lists says so", async ({ page }) => {
  await open(page, "/w/acme/jobs", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs": { json: { items: [job("yearly", ["succeeded"])] } },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/fires": { json: { from_used: NOW, items: [] } },
  });
  await expect(page.getByRole("listitem").filter({ hasText: "yearly" })).toContainText(
    "Next run more than 31 days away",
  );
});

test("a job that is new when the list is read again has its next run, not one 31 days away", async ({ page }) => {
  await page.clock.install({ time: new Date(NOW) });
  const overrides: Overrides = {
    [`GET ${WS}/jobs`]: { json: { items: [job("moving", ["running"])] } },
    [`GET ${WS}/jobs/fires`]: { json: { from_used: NOW, items: [] } },
  };
  const stubs = await stubApi(page, overrides);
  await page.goto("/w/acme/jobs");
  const row = (name: string) => page.getByRole("listitem").filter({ hasText: name });
  await expect(row("moving")).toContainText("Next run more than 31 days away");
  await stubs.settled();
  const fire = { job_id: "job_added", job_name: "added", fire_time: "2026-12-14T02:00:00Z" };
  overrides[`GET ${WS}/jobs`] = { json: { items: [job("moving", ["running"]), job("added", [])] } };
  overrides[`GET ${WS}/jobs/fires`] = { json: { from_used: NOW, items: [fire] } };
  await page.clock.runFor(6_000);
  await expect(row("added")).toContainText("Next");
  await expect(row("added")).not.toContainText("31 days");
  // And not again with every further read of the list.
  await stubs.settled();
  const reads = () => stubs.sent.filter((s) => s.path === `${WS}/jobs/fires`).length;
  const before = reads();
  await page.clock.runFor(12_000);
  await stubs.settled();
  expect(reads()).toBe(before);
});

test("a job whose next run is not among the fires read still says that it has a schedule", async ({ page }) => {
  const jobs = [job("late", ["succeeded"]), job("by_hand", ["succeeded"])];
  jobs[1]!.definition = { ...jobs[1]!.definition, triggers: [] };
  await open(page, "/w/acme/jobs", {
    [`GET ${WS}/jobs`]: { json: { items: jobs } },
    [`GET ${WS}/jobs/fires`]: { json: { from_used: NOW, items: [], next_page_token: "p2" } },
  });
  const row = (name: string) => page.getByRole("listitem").filter({ hasText: name });
  await expect(row("late")).toContainText("On a schedule");
  await expect(row("by_hand")).toBeVisible();
  await expect(row("by_hand")).not.toContainText("On a schedule");
});

test("a server that sends no recent runs: the list does not claim there were none", async ({ page }) => {
  const unknown = { ...job("nightly", ["succeeded"]), recent_runs: undefined };
  await open(page, "/w/acme/jobs", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs": { json: { items: [unknown] } },
  });
  const row = page.getByRole("list", { name: "List of jobs" }).getByRole("listitem").filter({ hasText: "nightly" });
  await expect(row).toBeVisible();
  await expect(row).not.toContainText("No runs yet");
});

test("no jobs yet", async ({ page }) => {
  await open(page, "/w/acme/jobs", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs": { json: { items: [] } },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_CREATE_JOB },
  });
  await expect(page.getByRole("heading", { name: "No jobs yet" })).toBeVisible();
  await expect(page.getByRole("link", { name: "New", exact: true }).first()).toBeVisible();
});

test("none failing: show all", async ({ page }) => {
  const overrides: Overrides = { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs": { json: { items: [] } } };
  // stubApi reads this object on each call, so a later answer is set by changing it.
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page, overrides);
  await page.goto("/w/acme/jobs?failing=1");
  await expect(page.getByRole("heading", { name: "No job's last run failed" })).toBeVisible();
  overrides["GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs"] = { json: { items: [job("ok", ["succeeded"])] } };
  await page.getByRole("button", { name: "Show all jobs" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs$/);
  await expect(page.getByRole("list", { name: "List of jobs" })).toContainText("ok");
});

// Job detail: the server's `GET …/jobs/{job}`, `GET …/runs?job=`, `:run`, `:pause`, `:resume`, versions.
const DETAIL: Overrides = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/daily_device_stats": { json: DAILY },
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs": { json: JOB_RUNS },
};

test("a job's runs, tasks, schedule and code; Run now queues one", async ({ page }) => {
  const stubs = await open(page, "/w/acme/jobs", {
    ...DETAIL,
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats:run": {
      status: 202,
      json: fullRun(213, "queued"),
    },
  });
  await page.getByRole("link", { name: "daily_device_stats" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_daily_device_stats$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("daily_device_stats");
  const runs = page.getByRole("list", { name: "Runs of this job" });
  await expect(runs.getByRole("listitem").first()).toContainText("Failed after 4 minutes 2 seconds");
  await expect(runs.getByRole("listitem").nth(1)).toContainText("Manual");
  await expect(runs.getByRole("link").first()).toHaveAttribute("href", /\/runs\/run_212$/);
  expect(
    stubs.sent.some(
      (s) =>
        s.method === "GET" &&
        s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs" &&
        s.request.url().includes("job=job_daily_device_stats"),
    ),
  ).toBe(true);

  await page.getByRole("button", { name: "Run now" }).click();
  await expect(page.getByRole("status").filter({ hasText: "queued" })).toHaveText(
    "A new run is queued. Open the new run",
  );
  const post = stubs.sent.find((s) => s.method === "POST" && s.path.endsWith("/jobs/job_daily_device_stats:run"));
  expect(post?.request.headers()["idempotency-key"]).toMatch(/^[0-9a-f-]{36}$/);
  await expect(page.getByRole("link", { name: "Open the new run" })).toHaveAttribute("href", /\/runs\/run_213$/);

  await page.getByRole("link", { name: "Steps in detail" }).click();
  await expect(page).toHaveURL(/\?tab=tasks$/);
  const tasks = page.getByRole("region", { name: "Steps of this job" });
  await expect(tasks.getByRole("row").filter({ hasText: "aggregate" })).toContainText("extract");
  await expect(tasks.getByRole("row").filter({ hasText: "extract" }).first()).toContainText("Statements: 2");

  await page.getByRole("link", { name: "Versions and definition" }).click();
  await expect(page).toHaveURL(/\?tab=settings$/);
  const definition = page.getByLabel("The job's definition");
  await expect(definition).toBeHidden();
  await page.locator(".jb-definition > summary").click();
  await expect(definition).toContainText('"key": "aggregate"');
});

test("a job's page: what broke it, its steps, its runs as bars and as a list, its settings", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, "/w/acme/jobs/daily_device_stats", DETAIL);
  // The step that broke it, and what it wrote last.
  const broke = page.getByRole("region", { name: "Division by zero in amount / units." });
  await expect(broke).toContainText("extract");
  await expect(broke.getByRole("link", { name: "See the run" })).toHaveAttribute("href", /\/runs\/run_212$/);
  // The step after it did not go wrong itself.
  const steps = page.getByRole("region", { name: "Steps", exact: true });
  await expect(steps).toContainText("extract");
  await expect(steps).toContainText("Did not run");
  await expect(steps).not.toContainText("Upstream failed");
  await expect(page.locator(".jb-took-bar")).toHaveCount(2);
  await expect(page.locator(".jb-took-bar.jb-bar--err")).toHaveCount(1);

  const settings = page.getByRole("complementary", { name: "Settings" });
  await expect(settings).toContainText("Asia/Kolkata");
  await expect(settings.getByRole("link", { name: "See who" })).toHaveAttribute("href", /\?tab=access$/);
  // The other jobs stand beside it, this one marked.
  const others = page.getByRole("complementary", { name: "Jobs" });
  await expect(others.getByRole("link", { name: "daily_device_stats" })).toHaveAttribute("aria-current", "page");
  await expect(page.getByRole("main").getByRole("link", { name: "Jobs", exact: true })).toHaveCount(0);

  // On a phone the list is not beside it, so the page has the way back.
  await page.setViewportSize({ width: 390, height: 844 });
  await page.getByRole("main").getByRole("link", { name: "Jobs", exact: true }).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs$/);
});

test("a job's runs: the first five, then all of them", async ({ page }) => {
  const items = Array.from({ length: 8 }, (_, i) => fullRun(212 - i, "succeeded"));
  await open(page, "/w/acme/jobs/daily_device_stats", { ...DETAIL, [`GET ${WS}/runs`]: { json: { items } } });
  const runs = page.getByRole("list", { name: "Runs of this job" }).getByRole("listitem");
  await expect(runs).toHaveCount(5);
  await page.getByRole("button", { name: "Show more" }).click();
  await expect(runs).toHaveCount(8);
  await expect(page.getByRole("button", { name: "Show more" })).toHaveCount(0);
});

test("Pause and Resume answer with the job; a refused pause says so", async ({ page }) => {
  const overrides: Overrides = {
    ...DETAIL,
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats:pause": {
      json: { ...DAILY, paused: true },
    },
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats:resume": { json: DAILY },
  };
  // stubApi reads this object on each call, so a later answer is set by changing it.
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page, overrides);
  await page.goto("/w/acme/jobs/daily_device_stats");
  const more = page.getByRole("button", { name: "More actions: daily_device_stats" });
  const paused = page.getByText("Paused: the schedule starts no runs");
  await more.click();
  await page.getByRole("menuitem", { name: "Pause" }).click();
  await expect(paused).toBeVisible();
  await more.click();
  await page.getByRole("menuitem", { name: "Resume" }).click();
  await expect(paused).toBeHidden();

  overrides["POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats:pause"] = {
    status: 403,
    json: { error: { code: "permission_denied", message: "You cannot pause this job.", support_id: "req_1" } },
  };
  await more.click();
  await page.getByRole("menuitem", { name: "Pause" }).click();
  await expect(page.getByText("The job could not be paused")).toBeVisible();
});

test("versions of a job; an unknown job says so", async ({ page }) => {
  await open(page, "/w/acme/jobs/daily_device_stats", {
    ...DETAIL,
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats/versions": {
      json: {
        items: [
          { number: 3, definition: DAILY.definition, created_at: "2026-11-27T10:00:00Z", created_by: ASHA },
          { number: 2, definition: DAILY.definition, created_at: "2026-11-20T10:00:00Z", created_by: ASHA },
        ],
      },
    },
  });
  await page.getByRole("link", { name: "Versions and definition" }).click();
  const versions = page.getByRole("region", { name: "Versions of this job" });
  await expect(versions.getByRole("row").filter({ hasText: "Current" })).toContainText("3");
  await expect(versions.getByRole("row").filter({ hasText: "Current" })).toContainText("Asha Rao");

  await open(page, "/w/acme/jobs/gone", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/gone": {
      status: 404,
      json: { error: { code: "not_found", message: "No such job.", support_id: "req_2" } },
    },
  });
  await expect(page.getByRole("heading", { level: 1, name: "No such job" })).toBeVisible();
});

test("a failed run: the error and what to do first, then its steps, then what the chosen one wrote", async ({
  page,
}) => {
  await open(page, "/w/acme/jobs/daily_device_stats");
  await page.getByRole("link", { name: "See the run" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_daily_device_stats\/runs\/run_212$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Yesterday, 02:00");
  const failure = page.getByRole("region", { name: "Division by zero in amount / units." });
  await expect(failure).toContainText("In step extract, after 2 minutes.");
  await expect(failure.getByRole("link", { name: "Change this step" })).toHaveAttribute(
    "href",
    "/w/acme/jobs/job_daily_device_stats/edit?step=extract&version=3&statement=2",
  );
  await expect(failure.getByRole("button", { name: "Repair" })).toBeVisible();
  await failure.getByText("Details for support").click();
  await expect(failure).toContainText("DIVIDE_BY_ZERO");
  await expect(failure).toContainText("run_212");
  await expect(failure.getByRole("link", { name: "Open the query" })).toHaveAttribute("href", "/w/acme/queries/q_8a02");

  // The step that broke the run, and the one that only did not run because of it.
  const steps = page.getByRole("list", { name: "Steps" });
  await expect(steps.getByRole("listitem")).toHaveCount(2);
  await expect(steps.getByRole("listitem").first()).toContainText("Failed after 2 minutes");
  await expect(steps.getByRole("listitem").last()).toContainText("Did not run");
  const task = page.getByRole("region", { name: "Step extract", exact: true });
  await expect(task).toHaveCount(0);
  await steps.getByRole("link", { name: "extract" }).click();
  await expect(page).toHaveURL(/\?task=extract$/);
  await expect(page.getByRole("heading", { name: "Step extract" })).toBeFocused();
  const last = task.getByRole("listitem").first();
  await expect(last).toContainText("Attempt 2, failed after 2 minutes");
  // The class of the error is under "Details for support" and in the log.
  await expect(last).not.toContainText("DIVIDE_BY_ZERO");
  await expect(last.getByRole("link", { name: "Query 2" })).toHaveAttribute("href", "/w/acme/queries/q_8a02");
  await expect(task.getByRole("listitem").last()).toContainText("Attempt 1, failed after 1 minute");
  const log = page.getByRole("region", { name: "Log of extract" });
  await expect(log.getByRole("listitem")).toHaveCount(4);
  await expect(log).toContainText("Division by zero in amount / units. [DIVIDE_BY_ZERO]");

  // The attempt before it: its log, kept in the address.
  await task.getByRole("link", { name: "Log of attempt 1" }).click();
  await expect(page).toHaveURL(/\?task=extract&attempt=/);
  await expect(log).toContainText("The table main.ops.readings does not exist.");
  await expect(log).not.toContainText("Division by zero");
  await page.reload();
  await expect(log).toContainText("The table main.ops.readings does not exist.");

  // The picture of the order opens on a press, and chooses a step too.
  await page.getByText("Order and times").click();
  const graph = page.getByRole("region", { name: "Order of the steps" });
  await expect(graph.getByRole("button", { name: /extract/ })).toHaveAttribute("aria-pressed", "true");
  // Only one task ever started, so there is no timeline.
  await expect(page.getByRole("list", { name: "When each step ran" })).toHaveCount(0);
  await graph.getByRole("button", { name: /aggregate/ }).click();
  await expect(page).toHaveURL(/\?task=aggregate$/);
  await expect(page.getByRole("region", { name: "Step aggregate", exact: true })).toContainText("Did not run");
  await expect(page.getByText("This step has not started, so it has no log.")).toBeVisible();
  await expect(task).toHaveCount(0);
  // An ended run has no Cancel, and one that failed is repaired, not run again.
  await expect(page.getByRole("button", { name: "Cancel run" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Run again" })).toHaveCount(0);
});

test("a failed run on a phone: its two buttons stay in reach, and Repair opens the same window", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page, "/w/acme/jobs/daily_device_stats/runs/run_212");
  await expect(page.getByRole("link", { name: "Change this step" })).toHaveCount(1);
  await expect(page.getByRole("link", { name: "Change this step" })).toBeInViewport({ ratio: 1 });
  const repair = page.getByRole("button", { name: "Repair", exact: true });
  await expect(repair).toBeInViewport({ ratio: 1 });
  await repair.click();
  await expect(page.getByRole("dialog", { name: "Repair this run" })).toBeVisible();
});

test("Change this step opens the job at the statement that failed", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 700 });
  // The step stands far down: three others come before it.
  const before = ["one", "two", "three"].map((key) => ({ key, kind: "sql", statements: ["SELECT 0"] }));
  const definition = { ...DAILY.definition, tasks: [...before, ...DAILY.definition.tasks] };
  await open(page, "/w/acme/jobs/daily_device_stats/runs/run_212", {
    [`GET ${WS}/jobs/job_daily_device_stats`]: { json: { ...DAILY, definition } },
  });
  const change = page.getByRole("link", { name: "Change this step" });
  await expect(change).toHaveAttribute("href", /&version=3&statement=2$/);
  await change.click();
  const step = page.getByRole("complementary", { name: "extract", exact: true });
  await expect(step.getByLabel("Statement 2")).toBeFocused();
  await expect(step.getByLabel("Statement 2")).toBeInViewport({ ratio: 1 });
  // The same from the address alone.
  await page.reload();
  await expect(step.getByLabel("Statement 2")).toBeFocused();
  await expect(step.getByLabel("Statement 2")).toBeInViewport({ ratio: 1 });
  // Counted in another version of the job it may be other SQL: the step's first one, as without a statement.
  await page.goto("/w/acme/jobs/job_daily_device_stats/edit?step=extract&version=2&statement=2");
  await expect(step.getByLabel("Statement 1")).toBeFocused();
  // Without the statement the step's first one; a step the job no longer has opens the form as ever.
  await page.goto("/w/acme/jobs/job_daily_device_stats/edit?step=extract");
  await expect(step.getByLabel("Statement 1")).toBeFocused();
  await expect(step.getByRole("heading", { name: "extract" })).toBeInViewport({ ratio: 1 });
  await page.goto("/w/acme/jobs/job_daily_device_stats/edit?step=gone");
  await expect(page.getByLabel("Name", { exact: true })).toBeInViewport({ ratio: 1 });
});

test("a run on a phone: Details stand right after the steps; one that went well has Run again in reach", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page, "/w/acme/jobs/daily_device_stats/runs/run_211", {
    [`GET ${WS}/runs/run_211`]: { json: fullRun(211, "succeeded") },
  });
  await expect(page.getByRole("button", { name: "Run again" })).toBeInViewport({ ratio: 1 });
  const details = page.locator(".jb-set");
  await expect(details).toBeVisible();
  const steps = await page.getByRole("list", { name: "Steps" }).boundingBox();
  const under = await details.boundingBox();
  const gap = (under?.y ?? 0) - ((steps?.y ?? 0) + (steps?.height ?? 0));
  expect(gap).toBeGreaterThan(0);
  expect(gap).toBeLessThan(200);
});

test("the list on a phone has no Filters button until the address sets one", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page, "/w/acme/jobs");
  await expect(page.getByRole("list", { name: "List of jobs" })).toBeVisible();
  await expect(page.getByRole("button", { name: /^Filters/ })).toBeHidden();
  await page.goto("/w/acme/jobs?failing=1");
  await expect(page.getByRole("button", { name: /^Filters/ })).toBeVisible();
});

test("beside a run: the job's runs with this one marked, and what it ran with", async ({ page }) => {
  await open(page, "/w/acme/jobs/daily_device_stats/runs/run_212", {
    [`GET ${WS}/runs/run_212`]: { json: fullRun(212, "failed", { parameters: { day: "2026-11-27" } }) },
  });
  const runs = page.getByRole("navigation", { name: "Runs of this job" });
  await expect(runs.getByRole("link")).toHaveCount(2);
  await expect(runs.locator('[aria-current="page"]')).toHaveAttribute("href", /\/runs\/run_212$/);
  const details = page.locator(".jb-set");
  await expect(details).toContainText("Started by Schedule");
  await expect(details).toContainText("4 minutes");
  await expect(details).toContainText("day 2026-11-27");
  await expect(details).toContainText("run_212");
});

test("a run whose tasks all ran: the timeline has one line for each", async ({ page }) => {
  await open(page, "/w/acme/jobs/daily_device_stats/runs/run_211", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs/run_211": { json: fullRun(211, "succeeded") },
  });
  await expect(page.getByText("Took 4 minutes 2 seconds.")).toBeVisible();
  await page.getByText("Order and times").click();
  const lines = page.getByRole("list", { name: "When each step ran" }).getByRole("listitem");
  await expect(lines).toHaveCount(2);
  await expect(lines.first()).toContainText("extract");
  await expect(lines.last()).toContainText("aggregate");
  await fitsEverywhere(page, page.getByRole("main"));
});

test("Run again starts the job with the values this run had, and links to the new run", async ({ page }) => {
  const parameters = { day: "2026-11-27" };
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats/runs/run_211", {
    // A run of a backfill: its `run.date` is no parameter of the job, and the server would refuse it.
    [`GET ${WS}/runs/run_211`]: {
      json: fullRun(211, "succeeded", { parameters: { ...parameters, "run.date": "2026-11-27", dropped: "1" } }),
    },
    [`GET ${WS}/jobs/job_daily_device_stats`]: {
      json: { ...DAILY, definition: { ...DAILY.definition, parameters: { day: "today", region: "eu" } } },
    },
    [`POST ${WS}/jobs/job_daily_device_stats:run`]: [
      { status: 503, json: { error: { code: "unavailable", message: "Try again." } } },
      { status: 202, json: fullRun(215, "queued", { parameters, ended_at: null }) },
    ],
  });
  const again = page.getByRole("button", { name: "Run again" });
  await again.click();
  await expect(page.getByText("The run could not start again")).toBeVisible();
  await again.click();
  const said = page.getByRole("status").filter({ hasText: "A new run is queued." });
  await expect(said).toBeFocused();
  await expect(said.getByRole("link", { name: "Open the new run" })).toHaveAttribute("href", /\/runs\/run_215$/);
  await expect(page.getByText("The run could not start again")).toHaveCount(0);
  const posts = stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith("/jobs/job_daily_device_stats:run"));
  expect(posts.map((s) => s.request.postDataJSON())).toEqual([{ parameters }, { parameters }]);
  // No answer came to the first: it may have started a run, so the second is the same write.
  const keys = posts.map((s) => s.request.headers()["idempotency-key"]);
  expect(keys[0]).toBeTruthy();
  expect(keys[1]).toBe(keys[0]);
});

test("Run again starts nothing once another person is signed in", async ({ page }) => {
  const overrides: Overrides = {
    [`GET ${WS}/runs/run_211`]: { json: fullRun(211, "succeeded", { parameters: { day: "2026-11-27" } }) },
    [`GET ${WS}/jobs/job_daily_device_stats`]: { json: DAILY },
    [`POST ${WS}/jobs/job_daily_device_stats:run`]: { status: 202, json: fullRun(215, "queued", { ended_at: null }) },
  };
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats/runs/run_211", overrides);
  const held: (() => void)[] = [];
  await page.route(
    (url) => url.pathname === `${WS}/jobs/job_daily_device_stats`,
    async (route) => {
      await new Promise<void>((done) => held.push(done));
      await route.fallback();
    },
  );
  await page.getByRole("button", { name: "Run again" }).click();
  await expect.poll(() => held.length).toBe(1);
  overrides["GET /api/v1/me"] = { json: { ...ME, id: "usr_ben", name: "Ben Ito" } };
  const asked = () => stubs.sent.filter((s) => s.path === "/api/v1/me").length;
  const before = asked();
  held[0]!();
  await expect.poll(asked).toBeGreaterThan(before);
  await page.waitForTimeout(500);
  expect(stubs.sent.filter((s) => s.path.endsWith(":run"))).toEqual([]);
});

test("Run again after a lost answer sends the same write, also when the job has dropped a parameter since", async ({
  page,
}) => {
  const parameters = { day: "2026-11-27", region: "eu" };
  let declared: object = { day: "today", region: "eu" };
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats/runs/run_211", {
    [`GET ${WS}/runs/run_211`]: { json: fullRun(211, "succeeded", { parameters }) },
    [`GET ${WS}/jobs/job_daily_device_stats`]: {
      json: () => ({ ...DAILY, definition: { ...DAILY.definition, parameters: declared } }),
    },
    [`POST ${WS}/jobs/job_daily_device_stats:run`]: [
      { status: 503, json: { error: { code: "unavailable", message: "Try again." } } },
      { status: 400, json: { error: { code: "invalid", message: "The job has no parameter region." } } },
      { status: 202, json: fullRun(215, "queued", { ended_at: null }) },
    ],
  });
  const posts = () => stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith(":run"));
  const again = page.getByRole("button", { name: "Run again" });
  for (const n of [1, 2, 3]) {
    await again.click();
    await expect.poll(() => posts().length).toBe(n);
    await expect(again).toBeEnabled();
    // The job drops the parameter after the first try.
    declared = { day: "today" };
  }
  await expect(page.getByRole("link", { name: "Open the new run" })).toHaveAttribute("href", /\/runs\/run_215$/);
  const keys = posts().map((s) => s.request.headers()["idempotency-key"]);
  // The second is the first once more. Its values were refused, so the third takes those the job has now.
  expect(posts().map((s) => s.request.postDataJSON())).toEqual([
    { parameters },
    { parameters },
    { parameters: { day: "2026-11-27" } },
  ]);
  expect(keys[1]).toBe(keys[0]);
  expect(keys[2]).not.toBe(keys[0]);
});

for (const [what, path, read] of [
  ["run", RUN_PAGE, `GET ${WS}/runs/run_212`],
  ["job", "/w/acme/jobs/job_daily_device_stats", `GET ${WS}/jobs/job_daily_device_stats`],
] as const) {
  test(`a ${what} read by someone who may not open the workspace any more is taken away`, async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    const REFUSED = {
      status: 403,
      json: { error: { code: "forbidden", message: "You may not read this.", support_id: "s" } },
    };
    const overrides: Overrides = { [read]: { json: what === "run" ? fullRun(212, "failed") : DAILY } };
    await page.clock.setFixedTime(new Date(NOW));
    const stubs = await stubApi(page, overrides);
    await page.goto(path);
    await expect(page.locator(".jb-set")).toBeVisible();
    await stubs.settled();
    for (const at of [read, `GET ${WS}/jobs`, `GET ${WS}/runs`]) overrides[at] = REFUSED;
    await page.clock.setFixedTime(new Date(Date.parse(NOW) + 600_000));
    await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
    await expect(page.getByRole("main").getByText("You may not read this.").first()).toBeVisible();
    await expect(page.locator(".jb-set")).toHaveCount(0);
    await expect(page.locator("body")).not.toContainText("orders_rollup");
    await stubs.settled();
    const asked = stubs.sent.length;
    await page.waitForTimeout(500);
    expect(stubs.sent.length - asked).toBeLessThanOrEqual(2);
  });
}

const UNAVAILABLE = { status: 503, json: { error: { code: "unavailable", message: "Try again." } } };

for (const [what, path, read] of [
  ["run", RUN_PAGE, `GET ${WS}/runs/run_212`],
  ["job", "/w/acme/jobs/job_daily_device_stats", `GET ${WS}/jobs/job_daily_device_stats`],
] as const) {
  test(`a ${what} that may no longer be read leaves nothing of it beside the page`, async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await open(page, path, {
      [read]: [
        { json: what === "run" ? fullRun(212, "failed") : DAILY },
        { status: 404, json: { error: { code: "not_found", message: "Not found." } } },
        UNAVAILABLE,
      ],
    });
    await expect(page.locator(".jb-set")).toBeVisible();
    const beside = page.getByRole("navigation", { name: "List of jobs" });
    if (what === "job") await expect(beside).toContainText("daily_device_stats");
    await page.clock.setFixedTime(new Date(Date.parse(NOW) + 600_000));
    await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
    await expect(page.getByRole("heading", { level: 1, name: `No such ${what}` })).toBeVisible();
    await expect(page.locator(".jb-set")).toHaveCount(0);
    if (what === "job") {
      await expect(beside).toContainText("orders_rollup");
      await expect(beside).not.toContainText("daily_device_stats");
    }
    // An answer that is no read brings nothing of it back.
    await page.clock.setFixedTime(new Date(Date.parse(NOW) + 1_200_000));
    await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
    await expect(page.getByRole("main").getByText("Try again.")).toBeVisible();
    await expect(page.locator(".jb-set")).toHaveCount(0);
    if (what === "job") await expect(beside).not.toContainText("daily_device_stats");
  });
}

for (const [what, path, read, action, press, answer] of [
  [
    "job",
    "/w/acme/jobs/job_daily_device_stats",
    `${WS}/jobs/job_daily_device_stats`,
    ":pause",
    async (page: Page) => {
      await page.getByRole("button", { name: "More actions: daily_device_stats" }).click();
      await page.getByRole("menuitem", { name: "Pause" }).click();
    },
    { ...DAILY, paused: true },
  ],
  [
    "run",
    RUN_PAGE,
    `${WS}/runs/run_212`,
    ":cancel",
    (page: Page) => page.getByRole("button", { name: "Cancel run" }).click(),
    fullRun(212, "cancelling", { ended_at: null }),
  ],
] as const) {
  test(`a late answer to ${action} does not bring back a ${what} that is gone`, async ({ page }) => {
    let release = () => {};
    const late = new Promise<void>((done) => (release = done));
    let gone = false;
    await page.clock.setFixedTime(new Date(NOW));
    await stubApi(page, {});
    await page.route(`**${read}`, (route) =>
      gone
        ? route.fulfill({ status: 404, json: { error: { code: "not_found", message: "Not found." } } })
        : route.fulfill({ json: what === "job" ? DAILY : fullRun(212, "running", { ended_at: null }) }),
    );
    await page.route(`**${read}${action}`, async (route) => {
      await late;
      await route.fulfill({ json: answer });
    });
    await page.goto(path);
    const sent = page.waitForRequest(`**${read}${action}`);
    await press(page);
    await sent;
    gone = true;
    await page.clock.setFixedTime(new Date(Date.parse(NOW) + 600_000));
    await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
    const no = page.getByRole("heading", { level: 1, name: `No such ${what}` });
    await expect(no).toBeVisible();
    const answered = page.waitForResponse(`**${read}${action}`);
    release();
    await (await answered).finished();
    await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
    await expect(no).toBeVisible();
    await expect(page.locator(".jb-set")).toHaveCount(0);
  });
}

test("a job opened in other capitals leaves the list too when it is gone and the list cannot be read", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, "/w/acme/jobs/Daily_Device_Stats", {
    ...DETAIL,
    [`GET ${WS}/jobs`]: [{ json: JOBS }, UNAVAILABLE],
    [`GET ${WS}/jobs/Daily_Device_Stats`]: [
      { json: DAILY },
      { status: 404, json: { error: { code: "not_found", message: "Not found." } } },
    ],
  });
  const beside = page.getByRole("navigation", { name: "List of jobs" });
  await expect(beside).toContainText("daily_device_stats");
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 600_000));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await expect(page.getByRole("heading", { level: 1, name: "No such job" })).toBeVisible();
  await expect(beside).toContainText("orders_rollup");
  await expect(beside).not.toContainText("daily_device_stats");
});

test("a job that is gone stays out of the list beside the next one while the list cannot be read", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, "/w/acme/jobs/job_daily_device_stats", {
    ...DETAIL,
    [`GET ${WS}/jobs`]: [{ json: JOBS }, UNAVAILABLE],
    [`GET ${WS}/jobs/job_daily_device_stats`]: [
      { json: DAILY },
      { status: 404, json: { error: { code: "not_found", message: "Not found." } } },
    ],
    [`GET ${WS}/jobs/job_orders_rollup`]: { json: job("orders_rollup", ["succeeded"]) },
  });
  const beside = page.getByRole("navigation", { name: "List of jobs" });
  await expect(beside).toContainText("daily_device_stats");
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 600_000));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await expect(page.getByRole("heading", { level: 1, name: "No such job" })).toBeVisible();
  await beside.getByRole("link", { name: "orders_rollup" }).click();
  await expect(page.getByRole("heading", { level: 1, name: "orders_rollup" })).toBeVisible();
  await expect(beside).toContainText("orders_rollup");
  await expect(beside).not.toContainText("daily_device_stats");
});

test("values typed for a job do not go to another job that has its name now", async ({ page }) => {
  const withDay = { ...DAILY, definition: { ...DAILY.definition, parameters: { day: "today" } } };
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats", {
    ...DETAIL,
    [`GET ${WS}/jobs/daily_device_stats`]: [{ json: withDay }, { json: { ...withDay, id: "job_replacement" } }],
    [`GET ${WS}/runs`]: { json: { items: [] } },
    [`POST ${WS}/jobs/job_replacement:run`]: { status: 202, json: fullRun(215, "queued", { ended_at: null }) },
  });
  await page.getByRole("button", { name: "Run now" }).click();
  await page.getByLabel("day", { exact: true }).fill("2026-11-20");
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 600_000));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await expect(page.getByLabel("day", { exact: true })).toHaveCount(0);
  await page.getByRole("button", { name: "Run now" }).click();
  await expect(page.getByLabel("day", { exact: true })).toHaveValue("today");
  expect(stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith(":run"))).toEqual([]);
});

test("a job opened by its name: values for a run stay when a refresh fails, and the run goes to its id", async ({
  page,
}) => {
  const withDay = { ...DAILY, definition: { ...DAILY.definition, parameters: { day: "today" } } };
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats", {
    ...DETAIL,
    [`GET ${WS}/jobs/daily_device_stats`]: [{ json: withDay }, UNAVAILABLE],
    [`POST ${WS}/jobs/job_daily_device_stats:run`]: { status: 202, json: fullRun(215, "queued", { ended_at: null }) },
  });
  await page.getByRole("button", { name: "Run now" }).click();
  await page.getByLabel("day", { exact: true }).fill("2026-11-20");
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 600_000));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await expect(page.getByRole("main").getByText("Try again.")).toBeVisible();
  await expect(page.getByLabel("day", { exact: true })).toHaveValue("2026-11-20");
  await page.getByRole("button", { name: "Start the run" }).click();
  await expect
    .poll(() => posted(stubs, "/jobs/job_daily_device_stats:run"))
    .toEqual([{ parameters: { day: "2026-11-20" } }]);
});

test("a run that just ended: Repair waits for its last attempts", async ({ page }) => {
  let answer = () => {};
  const last = new Promise<void>((done) => (answer = done));
  // The run ends when the test says so. Every read of its attempts that begins after that waits for `answer`.
  let ends = false;
  let over = false;
  let held = 0;
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page, {});
  await page.route(`**${WS}/runs/run_212`, async (route) => {
    over = ends;
    await route.fulfill({ json: over ? fullRun(212, "failed") : fullRun(212, "running", { ended_at: null }) });
  });
  // The job's page says it still runs, too: the attempts of a run that ended are kept as its last ones.
  await page.route(
    (url) => url.pathname === `${WS}/runs`,
    (route) => route.fulfill({ json: { items: [fullRun(212, "running", { ended_at: null })] } }),
  );
  await page.route(`**${WS}/runs/run_212/tasks*`, async (route) => {
    if (over) {
      held++;
      await last;
    }
    await route.fulfill({ json: RUN_212_TASKS });
  });
  // From the job's page, so its definition is there when Repair opens: only the attempts can hold the dialog back.
  await page.goto("/w/acme/jobs/job_daily_device_stats");
  await page.getByRole("main").locator('a[href$="/runs/run_212"]').first().click();
  // The attempts read while it ran are there: these must not be taken for the last ones. The job's page has a region
  // Steps too, so the run's own page comes first; only it can cancel the run.
  await expect(page).toHaveURL(/\/runs\/run_212$/);
  await expect(page.getByRole("button", { name: "Cancel run" })).toBeVisible();
  // A step is a link once its attempts are read.
  await expect(
    page.getByRole("region", { name: "Steps", exact: true }).locator('a[href*="task=extract"]'),
  ).toBeVisible();
  ends = true;
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 600_000));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await expect.poll(() => held).toBeGreaterThan(0);
  await page.getByRole("button", { name: "Repair", exact: true }).click();
  const go = page.getByRole("dialog", { name: "Repair this run" }).getByRole("button", { name: "Repair", exact: true });
  await expect(go).toBeVisible();
  await expect(go).toBeDisabled();
  answer();
  await expect(go).toBeEnabled();
});

test("a run repaired with a newer version shows only the steps the job has now", async ({ page }) => {
  const [first] = RUN_212_TASKS.items;
  const attempt = (task_key: string, state: string, repair_pass: number) => ({
    ...first,
    id: `att_${task_key}_${repair_pass}`,
    task_key,
    state,
    repair_pass,
    error_class: null,
  });
  const repaired = fullRun(212, "succeeded", { repair_pass: 1, job_version: DAILY.current_version });
  await open(page, "/w/acme/jobs/job_daily_device_stats", {
    [`GET ${WS}/runs`]: { json: { items: [repaired] } },
    [`GET ${WS}/runs/run_212/tasks`]: {
      json: {
        items: [
          attempt("removed_step", "failed", 0),
          attempt("extract", "succeeded", 1),
          attempt("aggregate", "succeeded", 1),
        ],
      },
    },
  });
  const steps = page.getByRole("region", { name: "Steps", exact: true });
  await expect(steps).toContainText("extract");
  await expect(steps).toContainText("1 minute");
  await expect(steps).not.toContainText("removed_step");
});

test("a failed attempt the top of the page does not explain says its error class", async ({ page }) => {
  await open(page, `${RUN_PAGE}?task=extract`);
  const attempts = page.getByRole("region", { name: "Step extract" }).getByRole("listitem");
  await expect(attempts.filter({ hasText: "Attempt 1" })).toContainText("TABLE_OR_VIEW_NOT_FOUND");
  await expect(attempts.filter({ hasText: "Attempt 2" })).toBeVisible();
});

test("New opened right after typing a search stays open, and the search is asked for", async ({ page }) => {
  await open(page, "/w/acme/jobs", {
    [`GET ${WS}/me/capabilities`]: { json: CAPABILITIES_CREATE_JOB },
  });
  const add = page.getByRole("link", { name: "New", exact: true });
  await expect(add).toBeVisible();
  await page.getByRole("searchbox").fill("daily");
  // Within the wait of the search.
  await add.evaluate((el) => (el as HTMLElement).click());
  await expect(page).toHaveURL(/\?q=daily&new=job$/);
  await expect(page.getByRole("dialog", { name: "New job" })).toBeVisible();
});

test("Run now again after an answer that did not come sends the same key; the run after it has its own", async ({
  page,
}) => {
  const stubs = await open(page, "/w/acme/jobs/job_daily_device_stats", {
    [`POST ${WS}/jobs/job_daily_device_stats:run`]: [
      { status: 503, json: { error: { code: "unavailable", message: "Try again." } } },
      { status: 202, json: fullRun(215, "queued", { ended_at: null }) },
      { status: 202, json: fullRun(216, "queued", { ended_at: null }) },
    ],
  });
  const keys = () =>
    stubs.sent
      .filter((s) => s.method === "POST" && s.path.endsWith("/jobs/job_daily_device_stats:run"))
      .map((s) => s.request.headers()["idempotency-key"]);
  const go = page.getByRole("button", { name: "Run now" });
  const link = page.getByRole("link", { name: "Open the new run" });
  await go.click();
  await expect(page.getByText("The run could not start")).toBeVisible();
  await go.click();
  await expect(link).toHaveAttribute("href", /\/runs\/run_215$/);
  await go.click();
  await expect(link).toHaveAttribute("href", /\/runs\/run_216$/);
  expect(keys()).toHaveLength(3);
  expect(keys()[1]).toBe(keys()[0]);
  expect(keys()[2]).not.toBe(keys()[0]);
});

test("Run now again with the same values is the same write, also when the job's own have changed since", async ({
  page,
}) => {
  const job = (day: string, version: number) => ({
    json: { ...DAILY, version, definition: { ...DAILY.definition, parameters: { day, region: "eu" } } },
  });
  const stubs = await open(page, "/w/acme/jobs/job_daily_device_stats", {
    [`GET ${WS}/jobs/job_daily_device_stats`]: job("today", 8),
    // Someone has given it another day meanwhile: the answer to Pause holds the job as it is now.
    [`POST ${WS}/jobs/job_daily_device_stats:pause`]: job("yesterday", 9),
    [`POST ${WS}/jobs/job_daily_device_stats:run`]: [
      { status: 503, json: { error: { code: "unavailable", message: "Try again." } } },
      { status: 503, json: { error: { code: "unavailable", message: "Try again." } } },
      { status: 202, json: fullRun(215, "queued", { ended_at: null }) },
    ],
  });
  const posts = () => stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith(":run"));
  await page.getByRole("button", { name: "Run now" }).click();
  const form = page.getByRole("form", { name: "Parameters of this run" });
  const start = form.getByRole("button", { name: "Start the run" });
  await start.click();
  await expect.poll(() => posts().length).toBe(1);
  await expect(start).toBeEnabled();
  await page.getByRole("button", { name: "More actions: daily_device_stats" }).click();
  await page.getByRole("menuitem", { name: "Pause" }).click();
  await expect.poll(() => stubs.sent.filter((s) => s.path.endsWith(":pause")).length).toBe(1);
  await expect(start).toBeEnabled();
  await start.click();
  await expect.poll(() => posts().length).toBe(2);
  await expect(start).toBeEnabled();
  // Another value is another run.
  await form.getByLabel("region").fill("us");
  await start.click();
  await expect(page.getByRole("link", { name: "Open the new run" })).toHaveAttribute("href", /\/runs\/run_215$/);
  expect(posts().map((s) => s.request.postDataJSON())).toEqual([
    { parameters: { day: "today", region: "eu" } },
    { parameters: { day: "today", region: "eu" } },
    { parameters: { day: "today", region: "us" } },
  ]);
  const keys = posts().map((s) => s.request.headers()["idempotency-key"]);
  expect(keys[1]).toBe(keys[0]);
  expect(keys[2]).not.toBe(keys[0]);
});

test("Run now with the values the job has by now is another run than the one without an answer", async ({ page }) => {
  const job = (day: string, version: number) => ({
    json: { ...DAILY, version, definition: { ...DAILY.definition, parameters: { day } } },
  });
  const stubs = await open(page, "/w/acme/jobs/job_daily_device_stats", {
    [`GET ${WS}/jobs/job_daily_device_stats`]: job("today", 8),
    [`POST ${WS}/jobs/job_daily_device_stats:pause`]: job("yesterday", 9),
    [`POST ${WS}/jobs/job_daily_device_stats:run`]: [
      { status: 503, json: { error: { code: "unavailable", message: "Try again." } } },
      { status: 202, json: fullRun(215, "queued", { ended_at: null }) },
    ],
  });
  const posts = () => stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith(":run"));
  const run = page.getByRole("button", { name: "Run now" });
  await run.click();
  const form = page.getByRole("form", { name: "Parameters of this run" });
  await expect(form.getByLabel("day")).toHaveValue("today");
  const start = form.getByRole("button", { name: "Start the run" });
  await start.click();
  await expect.poll(() => posts().length).toBe(1);
  await expect(start).toBeEnabled();
  await page.getByRole("button", { name: "More actions: daily_device_stats" }).click();
  await page.getByRole("menuitem", { name: "Pause" }).click();
  await expect.poll(() => stubs.sent.filter((s) => s.path.endsWith(":pause")).length).toBe(1);
  await expect(start).toBeEnabled();
  // Closed and asked again: the form has the job's new day.
  await run.click();
  await expect(form).toHaveCount(0);
  await run.click();
  await expect(form.getByLabel("day")).toHaveValue("yesterday");
  await start.click();
  await expect(page.getByRole("link", { name: "Open the new run" })).toHaveAttribute("href", /\/runs\/run_215$/);
  // What the form shows is what is sent, so that a change of the job in between cannot run something else.
  expect(posts().map((s) => s.request.postDataJSON())).toEqual([
    { parameters: { day: "today" } },
    { parameters: { day: "yesterday" } },
  ]);
  const keys = posts().map((s) => s.request.headers()["idempotency-key"]);
  expect(keys[1]).not.toBe(keys[0]);
});

test("the list beside a job marks one that fails while it is open", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.clock.install({ time: new Date(NOW) });
  const overrides: Overrides = {
    [`GET ${WS}/jobs`]: { json: { items: [DAILY, job("orders_rollup", ["running", "succeeded"])] } },
  };
  await stubApi(page, overrides);
  await page.goto("/w/acme/jobs/job_daily_device_stats");
  const orders = page.getByRole("navigation", { name: "List of jobs" }).getByRole("link", { name: /^orders_rollup/ });
  await expect(orders).toHaveText("orders_rollup");
  overrides[`GET ${WS}/jobs`] = { json: { items: [DAILY, job("orders_rollup", ["failed", "succeeded"])] } };
  await page.clock.runFor(6_000);
  await expect(orders).toContainText("its last run failed");
});

test("a job whose last run failed says when it failed, not when it was queued", async ({ page }) => {
  const late = { queued_at: "2026-11-27T02:00:00Z", ended_at: "2026-11-27T05:30:00Z" };
  const attempt = { ...RUN_212_TASKS.items[0], state: "failed", ended_at: "2026-11-27T05:29:00Z" };
  await open(page, "/w/acme/jobs/job_daily_device_stats", {
    [`GET ${WS}/runs`]: { json: { items: [fullRun(212, "failed", late)] } },
    [`GET ${WS}/runs/run_212/tasks`]: { json: { items: [attempt] } },
  });
  await expect(page.getByText(/^Failed yesterday at 05:29, in step extract$/)).toBeVisible();
});

test("a job's page shows what broke the last repair, also when it ended between two reads", async ({ page }) => {
  await page.clock.install({ time: new Date(NOW) });
  const [, broke] = RUN_212_TASKS.items;
  // An older run still goes, so the list of runs is read every few seconds; the attempts of an ended run are not.
  const older = fullRun(211, "running", { ended_at: null });
  const overrides: Overrides = {
    [`GET ${WS}/runs`]: { json: { items: [fullRun(212, "failed"), older] } },
    [`GET ${WS}/runs/run_212/tasks`]: { json: { items: [broke] } },
  };
  await stubApi(page, overrides);
  await page.goto("/w/acme/jobs/job_daily_device_stats");
  await expect(page.getByRole("region", { name: "Division by zero in amount / units." })).toBeVisible();
  // Repaired elsewhere: it ran and failed again before the list of runs was read once more.
  // Each attempt's log says what broke it, and the first of the repair says another thing.
  const again = { ...broke, id: "att_r", repair_pass: 1, attempt: 1 };
  overrides[`GET ${WS}/runs`] = { json: { items: [fullRun(212, "failed", { repair_pass: 1 }), older] } };
  overrides[`GET ${WS}/runs/run_212/tasks`] = { json: { items: [broke, again] } };
  await page.clock.runFor(6_000);
  await expect(page.getByRole("region", { name: "The table main.ops.readings does not exist." })).toBeVisible();
  await expect(page.getByRole("region", { name: "Division by zero in amount / units." })).toHaveCount(0);
});

test("attempts asked for before a repair and answered after it are not taken for the repair's", async ({ page }) => {
  await page.clock.install({ time: new Date(NOW) });
  const [, broke] = RUN_212_TASKS.items;
  const older = fullRun(211, "running", { ended_at: null });
  const overrides: Overrides = {
    [`GET ${WS}/runs`]: { json: { items: [fullRun(212, "failed"), older] } },
    [`GET ${WS}/runs/run_212/tasks`]: {
      json: { items: [broke, { ...broke, id: "att_r", repair_pass: 1, attempt: 1 }] },
    },
  };
  await stubApi(page, overrides);
  let answer = () => {};
  const held = new Promise<void>((done) => (answer = done));
  let asked = 0;
  await page.route(`**${WS}/runs/run_212/tasks*`, async (route) => {
    asked += 1;
    if (asked > 1) return route.fallback();
    await held;
    await route.fulfill({ json: { items: [broke] } });
  });
  await page.goto("/w/acme/jobs/job_daily_device_stats");
  await expect.poll(() => asked).toBe(1);
  overrides[`GET ${WS}/runs`] = { json: { items: [fullRun(212, "failed", { repair_pass: 1 }), older] } };
  await page.clock.runFor(6_000);
  answer();
  await expect(page.getByRole("region", { name: "The table main.ops.readings does not exist." })).toBeVisible();
});

test("Change this step of a failed item opens the step it is an item of", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  const each = {
    key: "each",
    kind: "for_each",
    items: ["eu", "us"],
    task: { key: "one", kind: "sql", statements: ["SELECT 1"] },
  };
  const definition = { ...DAILY.definition, tasks: [each] };
  const attempt = { ...RUN_212_TASKS.items[1], id: "att_i", task_key: "each.0", state: "failed" };
  await open(page, RUN_PAGE, {
    [`GET ${WS}/jobs/job_daily_device_stats`]: { json: { ...DAILY, definition } },
    [`GET ${WS}/runs/run_212/tasks`]: { json: { items: [attempt] } },
  });
  const change = page.getByRole("link", { name: "Change this step" });
  await expect(change).toHaveAttribute("href", /\/edit\?step=each(&|$)/);
  await change.click();
  await expect(page.getByRole("complementary", { name: "each", exact: true })).toBeVisible();
});

test("another job chosen beside it: neither the parameters asked nor a late answer goes with it", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  const definition = { ...DAILY.definition, parameters: { day: "today" } };
  const orders = { ...DAILY, id: "job_orders_rollup", name: "orders_rollup", definition };
  await open(page, "/w/acme/jobs/job_daily_device_stats", {
    [`GET ${WS}/jobs/job_daily_device_stats`]: { json: { ...DAILY, definition } },
    [`GET ${WS}/jobs/job_orders_rollup`]: { json: orders },
  });
  let answer = () => {};
  const held = new Promise<void>((done) => (answer = done));
  await page.route("**/jobs/job_daily_device_stats:run", async (route) => {
    await held;
    await route.fulfill({ status: 202, json: fullRun(215, "queued", { ended_at: null }) });
  });
  const others = page.getByRole("complementary", { name: "Jobs" });
  const form = page.getByRole("form", { name: "Parameters of this run" });
  await page.getByRole("button", { name: "Run now" }).click();
  await form.getByRole("button", { name: "Start the run" }).click();
  await others.getByRole("link", { name: "orders_rollup" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("orders_rollup");
  await expect(form).toHaveCount(0);
  const answered = page.waitForResponse("**/jobs/job_daily_device_stats:run");
  answer();
  await answered;
  // The list is read again once the answer is dealt with.
  await expect(page.getByRole("button", { name: "Run now" })).toBeEnabled();
  await expect(page.getByText("A new run is queued.")).toHaveCount(0);
});

test("a cancel answered after another run was opened changes nothing there", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  const running = fullRun(213, "running", { ended_at: null });
  await open(page, "/w/acme/jobs/daily_device_stats/runs/run_213", {
    [`GET ${WS}/runs/run_213`]: { json: running },
    [`GET ${WS}/runs/run_213/tasks`]: { json: { items: [] } },
  });
  let answer = () => {};
  const held = new Promise<void>((done) => (answer = done));
  await page.route("**/runs/run_213:cancel", async (route) => {
    await held;
    await route.fulfill({ json: { ...running, state: "cancelling" } });
  });
  await page.getByRole("button", { name: "Cancel run" }).click();
  await page.getByRole("navigation", { name: "Runs of this job" }).getByRole("link").first().click();
  await expect(page).toHaveURL(/\/runs\/run_212$/);
  const repair = page.getByRole("button", { name: "Repair", exact: true });
  await expect(repair).toBeVisible();
  const answered = page.waitForResponse("**/runs/run_213:cancel");
  answer();
  await answered;
  // The list of runs is read again once the answer is dealt with.
  await expect(page.getByRole("navigation", { name: "Runs of this job" }).getByRole("link").first()).toBeVisible();
  await expect(repair).toBeVisible();
  await expect(page.getByRole("button", { name: "Cancel run" })).toHaveCount(0);
  await expect(page.getByText("Cancel asked")).toHaveCount(0);
});

test("a job that a file starts says so, not that someone has to", async ({ page }) => {
  const triggers = [{ kind: "file_arrived", path: "/Volumes/main/sales/in", min_interval_seconds: 60 }];
  await open(page, "/w/acme/jobs/job_daily_device_stats", {
    [`GET ${WS}/jobs/job_daily_device_stats`]: { json: { ...DAILY, definition: { ...DAILY.definition, triggers } } },
    [`GET ${WS}/jobs/fires`]: { json: { items: [] } },
  });
  await expect(page.getByText("No schedule: the job runs when a file arrives.")).toBeVisible();
  await expect(page.getByRole("complementary", { name: "Settings" })).toContainText("When a file arrives");
});

test("steps of a run of an older version are not shown as the job's steps now", async ({ page }) => {
  await open(page, "/w/acme/jobs/daily_device_stats", {
    [`GET ${WS}/jobs/daily_device_stats`]: { json: { ...DAILY, current_version: 4 } },
  });
  const steps = page.getByRole("region", { name: "Steps", exact: true });
  await expect(steps).toContainText("extract");
  await expect(steps).not.toContainText("Did not run");
});

test("jobs on one compute: the filter is in the address and sent to the server", async ({ page }) => {
  const stubs = await open(page, "/w/acme/jobs?compute=auto");
  const grid = page.getByRole("list", { name: "List of jobs" });
  const filter = page.getByRole("combobox", { name: "Compute", exact: true });
  await expect(filter).toHaveValue("auto");
  await expect(grid).toContainText("orders_rollup");
  expect(stubs.sent.some((s) => s.path === `${WS}/jobs` && s.request.url().includes("compute=auto"))).toBe(true);

  // A compute the lists do not have stays chosen, and no job matches it.
  await page.goto("/w/acme/jobs?compute=shared%3Agone");
  await expect(filter).toHaveValue("shared:gone");
  await expect(page.getByText("No job you can see matches these filters.")).toBeVisible();
  await page.getByRole("button", { name: "Show all jobs" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs$/);
  // The filter is there only while the address asks for it.
  await expect(filter).toHaveCount(0);
});

const OUTPUT = { state: "captured", row_count: 2, bytes: 2048, truncated: true, repair_pass: 0, attempt: 1 };
/** Run 211, whose `extract` task keeps its result; `about` is the answer to every read of it. */
const keeping = (about: object): Overrides => ({
  [`GET ${WS}/runs/run_211`]: { json: fullRun(211, "succeeded") },
  [`GET ${WS}/jobs/job_daily_device_stats/versions`]: {
    json: {
      items: [
        {
          id: "jv_3",
          number: 3,
          source: "ui",
          definition: {
            ...DAILY.definition,
            tasks: DAILY.definition.tasks.map((t) => (t.key === "extract" ? { ...t, capture_result: true } : t)),
          },
          created_at: "2026-11-27T10:00:00Z",
          created_by: ASHA,
        },
      ],
    },
  },
  [`GET ${WS}/runs/run_211/tasks/extract/output`]: { json: about },
});

test("a task that keeps its result shows its size, and its rows when asked", async ({ page }) => {
  const stubs = await open(
    page,
    "/w/acme/jobs/daily_device_stats/runs/run_211?task=extract",
    keeping({
      ...OUTPUT,
      columns: [
        { name: "device", type: "string" },
        { name: "readings", type: "bigint" },
      ],
      rows: [
        ["pump-1", 42],
        [null, 7],
      ],
    }),
  );
  const reads = () => stubs.sent.filter((s) => s.path.endsWith("/tasks/extract/output")).map((s) => s.request.url());
  await expect(page.getByText("2 rows, 2 KiB")).toBeVisible();
  await expect(page.getByText("Only the first rows are kept.")).toBeVisible();
  // Without the rows until they are asked for: each read of them is audited.
  expect(reads().every((u) => u.includes("rows=false"))).toBe(true);
  await page.getByRole("button", { name: "Show rows" }).click();
  const table = page.getByRole("region", { name: "Output of extract" });
  await expect(table.getByRole("row")).toHaveCount(3);
  await expect(table).toContainText("pump-1");
  await expect(table).toContainText("NULL");
  expect(reads().filter((u) => !u.includes("rows=false"))).toHaveLength(1);
  await fitsEverywhere(page, page.getByRole("main"));

  // A task that keeps nothing has no output.
  await page.goto("/w/acme/jobs/daily_device_stats/runs/run_211?task=aggregate");
  await expect(page.getByRole("heading", { name: "Log of aggregate" })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Output of aggregate" })).toHaveCount(0);
});

test("a task's output that is gone says why", async ({ page }) => {
  await open(
    page,
    "/w/acme/jobs/daily_device_stats/runs/run_211?task=extract",
    keeping({
      ...OUTPUT,
      state: "unavailable",
      row_count: 0,
      bytes: 0,
      truncated: false,
      reason: "the attempt did not succeed",
    }),
  );
  await expect(page.getByText("There is no output: the attempt did not succeed")).toBeVisible();
  await expect(page.getByRole("button", { name: "Show rows" })).toHaveCount(0);
});

test("rows another principal's attempt kept are refused in words", async ({ page }) => {
  await open(page, "/w/acme/jobs/daily_device_stats/runs/run_211?task=extract", keeping(OUTPUT));
  await expect(page.getByText("2 rows, 2 KiB")).toBeVisible();
  await page.route(/\/tasks\/extract\/output\?/, (route) =>
    route.fulfill({ status: 403, json: { error: { code: "permission_denied", message: "Not yours." } } }),
  );
  await page.getByRole("button", { name: "Show rows" }).click();
  await expect(page.getByText("Only the principal this attempt ran as can read its rows.")).toBeVisible();
});

test("the run page with its graph and log fits every screen size, light and dark", async ({ page }) => {
  test.setTimeout(120_000);
  await open(page, "/w/acme/jobs/daily_device_stats/runs/run_212?task=extract");
  await expect(page.getByRole("region", { name: "Log of extract" }).getByRole("listitem")).toHaveCount(4);
  await fitsEverywhere(page, page.getByRole("main"));
});

test("a run whose log cannot be read says so and tries again; the rest of the page stays", async ({ page }) => {
  const key = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs/run_212/logs";
  const overrides: Overrides = { [key]: { status: 503, json: { error: { code: "KRISHIV_UNAVAILABLE" } } } };
  await open(page, "/w/acme/jobs/daily_device_stats/runs/run_212?task=extract", overrides);
  const again = page.getByRole("button", { name: /Retry|Try again/ });
  await expect(again).toBeVisible();
  await expect(page.getByRole("region", { name: "Step extract", exact: true })).toBeVisible();
  delete overrides[key];
  await again.click();
  await expect(page.getByRole("region", { name: "Log of extract" }).getByRole("listitem")).toHaveCount(4);
});

test("the log of a task that still runs: its pages, then the lines the server sends", async ({ page }) => {
  const line = (n: number, message: string) =>
    JSON.stringify({ time: `2026-11-27T02:02:0${n}Z`, source: "statement", level: "info", message });
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page);
  const asked: string[] = [];
  await page.route(
    (url) => url.pathname.endsWith("/runs/run_212/logs"),
    (route) => {
      const params = new URL(route.request().url()).searchParams;
      const after = Number(params.get("after") ?? 0);
      const follow = params.get("follow") === "true";
      asked.push(`${follow ? "stream" : "page"} ${after}`);
      if (!follow) {
        const items = after === 0 ? [{ offset: 100, line: line(1, "Statement 1 started") }] : [];
        return route.fulfill({ json: { items, next_after: 100, repair_pass: 0, attempt: 2, ended: false } });
      }
      // The server's own text: the event's data is the stored line, its id where the next one starts.
      const body = [
        `event: line\nid: 200\ndata: ${line(2, "Statement 1 finished: 1 row")}\n\n`,
        "event: line\nid: 211\ndata: plain text\n\n",
        'event: end\ndata: {"next":null,"reason":"final"}\n\n',
      ].join("");
      return route.fulfill({ contentType: "text/event-stream", body });
    },
  );
  await page.goto("/w/acme/jobs/daily_device_stats/runs/run_212?task=extract");
  await stubs.settled();
  const lines = page.getByRole("region", { name: "Log of extract" }).getByRole("listitem");
  await expect(lines).toHaveCount(3);
  await expect(lines.nth(1)).toContainText("Statement 1 finished: 1 row");
  await expect(lines.nth(2)).toContainText("plain text");
  await expect(page.getByRole("alert")).toHaveCount(0);
  expect(asked).toContain("stream 100");
});

test("a job's tasks in its last runs: a cell opens that run on that task", async ({ page }) => {
  await open(page, "/w/acme/jobs/daily_device_stats?tab=tasks");
  const grid = page.getByRole("grid", { name: "Each step in the last runs" });
  const extract = grid.getByRole("row").filter({ hasText: "extract" });
  await expect(extract.getByRole("link")).toHaveCount(2);
  await extract.getByRole("link", { name: /Failed/ }).click();
  await expect(page).toHaveURL(/\/runs\/run_212\?task=extract$/);
  await expect(page.getByRole("region", { name: "Step extract", exact: true })).toBeVisible();
});

test("one run whose tasks cannot be read: the others stay in the grid, and a retry brings it back", async ({
  page,
}) => {
  test.setTimeout(120_000);
  const key = `GET ${WS}/runs/run_212/tasks`;
  const overrides: Overrides = { [key]: { status: 503, json: { error: { code: "KRISHIV_UNAVAILABLE" } } } };
  await open(page, "/w/acme/jobs/daily_device_stats?tab=tasks", overrides);
  const grid = page.getByRole("grid", { name: "Each step in the last runs" });
  const links = grid.getByRole("row").filter({ hasText: "extract" }).getByRole("link");
  const again = page.getByRole("button", { name: /Retry|Try again/ });
  await expect(again).toBeVisible();
  await expect(links).toHaveCount(1);
  await expect(links).toHaveAttribute("href", /\/runs\/run_211\?task=extract$/);
  await fitsEverywhere(page, page.getByRole("main"));
  delete overrides[key];
  await again.click();
  await expect(links).toHaveCount(2);
  await expect(again).toHaveCount(0);
});

test("jobs found by the start of their name; the address keeps the search", async ({ page }) => {
  await open(page, "/w/acme/jobs");
  const list = page.getByRole("list", { name: "List of jobs" });
  const search = page.getByLabel("Find a job");
  await expect(list).toContainText("daily_device_stats");
  await search.fill("WEEK");
  await expect(page).toHaveURL(/\/w\/acme\/jobs\?q=WEEK$/);
  await expect(list.getByRole("listitem")).toHaveCount(1);
  await expect(list).toContainText("weekly_export");
  await page.reload();
  await expect(search).toHaveValue("WEEK");
  await expect(list.getByRole("listitem")).toHaveCount(1);

  await search.fill("nothing_like_it");
  await expect(page.getByRole("heading", { name: "No job matches" })).toBeVisible();
  await page.getByRole("button", { name: "Show all jobs" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs$/);
  await expect(search).toHaveValue("");
  await expect(list).toContainText("daily_device_stats");
});

test("Show all jobs also drops a search that was typed a moment before", async ({ page }) => {
  await open(page, "/w/acme/jobs?q=nothing_like_it");
  const search = page.getByLabel("Find a job");
  const all = page.getByRole("button", { name: "Show all jobs" });
  await expect(all).toBeVisible();
  // Both in one task of the page, so the click always comes before the field's wait is over.
  await search.evaluate((field: HTMLInputElement) => {
    field.value = "nothing_else";
    field.dispatchEvent(new Event("input", { bubbles: true }));
    const buttons = [...document.querySelectorAll("button")];
    buttons.find((b) => b.textContent?.trim() === "Show all jobs")?.click();
  });
  await expect(page).toHaveURL(/\/w\/acme\/jobs$/);
  await expect(search).toHaveValue("");
  await page.waitForTimeout(400); // longer than the field waits before it asks
  await expect(page).toHaveURL(/\/w\/acme\/jobs$/);
  await expect(page.getByRole("list", { name: "List of jobs" })).toContainText("daily_device_stats");
});

test("a run's cost: shown with its unit once the server sends one, 0 included, and left out before", async ({
  page,
}) => {
  const RUN = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs/run_212";
  const url = "/w/acme/jobs/daily_device_stats/runs/run_212";
  const cost = page.locator(".jb-set > div").filter({ hasText: /^\s*Cost/ });
  const overrides: Overrides = { [RUN]: { json: fullRun(212, "failed", { cost: 12_345 }) } };
  await open(page, url, overrides);
  await expect(cost).toContainText("12,345");
  await expect(cost).toContainText("in the smallest unit of your operator's currency");
  overrides[RUN] = { json: fullRun(212, "failed", { cost: 0 }) };
  await page.reload();
  await expect(cost.locator("dd").first()).toHaveText("0");
  // A size without a rate (null), and a server that has no such field: no figure rather than a wrong one.
  for (const none of [{ cost: null }, {}]) {
    overrides[RUN] = { json: fullRun(212, "failed", none) };
    await page.reload();
    await expect(page.locator(".jb-set")).toContainText("Took");
    await expect(cost).toHaveCount(0);
  }
});

test("a running run: how long it has run, Cancel moves it to cancelling", async ({ page }) => {
  const running = fullRun(213, "running", { ended_at: null, started_at: "2026-11-28T17:40:00Z" });
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats/runs/run_213", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs/run_213": { json: running },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs/run_213/tasks": {
      json: { items: [{ ...RUN_212_TASKS.items[0], state: "running", ended_at: null, error_class: null }] },
    },
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs/run_213:cancel": { json: { ...running, state: "cancelling" } },
  });
  await expect(page.getByRole("list", { name: "Steps" })).not.toContainText("Failed");
  await expect(page.locator(".jb-set")).toContainText("1 minute");
  await page.getByRole("button", { name: "Cancel run" }).click();
  await expect(page.getByRole("status").filter({ hasText: "Cancel asked" })).toBeVisible();
  await expect(page.locator(".k-page-head")).toContainText("Cancelling");
  await expect(page.getByRole("button", { name: "Cancel run" })).toHaveCount(0);
  expect(
    stubs.sent.some(
      (s) => s.method === "POST" && s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs/run_213:cancel",
    ),
  ).toBe(true);
});

const API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
/** The bodies of the POSTs to `path`. */
const posted = (stubs: Awaited<ReturnType<typeof open>>, path: string) =>
  stubs.sent.filter((s) => s.method === "POST" && s.path === `${API}${path}`).map((s) => s.request.postDataJSON());

test("Repair re-runs only failed tasks: the dialog lists them, the run is queued again", async ({ page }) => {
  const [first, second, third] = RUN_212_TASKS.items;
  // extract succeeded at its second attempt, so only aggregate has to run.
  const items = [first, { ...second, state: "succeeded", error_class: null }, { ...third, state: "failed" }];
  const queued = fullRun(212, "queued", { repair_pass: 1, ended_at: null });
  const stubs = await open(page, RUN_PAGE, {
    [`GET ${API}/runs/run_212/tasks`]: { json: { items } },
    [`POST ${API}/runs/run_212:repair`]: { status: 202, json: queued },
  });
  await expect(page.getByRole("button", { name: "Replay from a step" })).toHaveCount(REPLAY_SERVED ? 1 : 0);
  await page.getByRole("button", { name: "Repair", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Repair this run" });
  const list = dialog.getByRole("region", { name: "Steps" });
  await expect(list.getByRole("listitem")).toHaveText(["aggregate Runs again", "extract Stays as it is"]);
  await expect(dialog.getByRole("radio")).toHaveCount(0); // the job still has the run's version
  await dialog.getByRole("button", { name: "Repair", exact: true }).click();
  await expect(dialog).toBeHidden();
  const status = page.getByRole("status").filter({ hasText: "Repair queued" });
  await expect(status).toContainText("repair pass 1");
  await expect(status).toBeFocused();
  await expect(page.getByRole("button", { name: "Repair", exact: true })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Cancel run" })).toBeVisible();
  expect(posted(stubs, "/runs/run_212:repair")).toEqual([{ version: "current" }]);
});

test("Repair of a job changed since: either version, each with its own tasks; a refusal stays in the dialog", async ({
  page,
}) => {
  const tasks = [...DAILY.definition.tasks, { key: "report", kind: "sql", statements: ["SELECT 3"] }];
  const changed = { ...DAILY, current_version: 4, definition: { ...DAILY.definition, tasks } };
  const made = { created_at: "2026-11-20T02:00:00Z", created_by: ASHA };
  const stubs = await open(page, RUN_PAGE, {
    [`GET ${API}/jobs/job_daily_device_stats`]: { json: changed },
    [`GET ${API}/jobs/job_daily_device_stats/versions`]: {
      json: {
        items: [
          { number: 4, definition: changed.definition, ...made },
          { number: 3, definition: DAILY.definition, ...made },
        ],
      },
    },
    [`POST ${API}/runs/run_212:repair`]: {
      status: 403,
      json: {
        error: {
          code: "quota_exceeded",
          message: "This run was repaired 20 times.",
          class: "KRISHIV_JOB_LIMIT_EXCEEDED",
          support_id: "s-2",
        },
      },
    },
  });
  await page.getByRole("button", { name: "Repair", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Repair this run" });
  const items = dialog.getByRole("region", { name: "Steps" }).getByRole("listitem");
  await expect(items).toHaveText(["extract Runs again", "aggregate Runs after it", "report Not run yet"]);
  await dialog.getByRole("radio", { name: "Version 3, the one this run started with" }).check();
  await expect(items).toHaveCount(2);
  await dialog.getByRole("button", { name: "Repair", exact: true }).click();
  await expect(dialog).toContainText("The run was not repaired");
  await expect(dialog).toContainText("This run was repaired 20 times.");
  expect(posted(stubs, "/runs/run_212:repair")).toEqual([{ version: "original" }]);
});

test("Repair of a run already repaired with a newer version still offers the version it started with", async ({
  page,
}) => {
  const tasks = [...DAILY.definition.tasks, { key: "report", kind: "sql", statements: ["SELECT 3"] }];
  const changed = { ...DAILY, current_version: 4, definition: { ...DAILY.definition, tasks } };
  const made = { created_at: "2026-11-20T02:00:00Z", created_by: ASHA };
  const repaired = fullRun(212, "failed", { job_version: 4, first_job_version: 3, repair_pass: 1 });
  const stubs = await open(page, RUN_PAGE, {
    [`GET ${API}/runs/run_212`]: { json: repaired },
    [`GET ${API}/jobs/job_daily_device_stats`]: { json: changed },
    [`GET ${API}/jobs/job_daily_device_stats/versions`]: {
      json: {
        items: [
          { number: 4, definition: changed.definition, ...made },
          { number: 3, definition: DAILY.definition, ...made },
        ],
      },
    },
    [`POST ${API}/runs/run_212:repair`]: { json: { ...repaired, job_version: 3, state: "queued", repair_pass: 2 } },
  });
  await page.getByRole("button", { name: "Repair", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Repair this run" });
  const items = dialog.getByRole("region", { name: "Steps" }).getByRole("listitem");
  await expect(items).toHaveCount(3);
  await dialog.getByRole("radio", { name: "Version 3, the one this run started with" }).check();
  await expect(items).toHaveCount(2);
  await dialog.getByRole("button", { name: "Repair", exact: true }).click();
  await expect(dialog).toBeHidden();
  expect(posted(stubs, "/runs/run_212:repair")).toEqual([{ version: "original" }]);
});

test("Repair again after an answer that did not come sends the same key until it is done", async ({ page }) => {
  // No answer, then the first try still runs, then the server answers what that try did.
  const stubs = await open(page, RUN_PAGE, {
    [`POST ${API}/runs/run_212:repair`]: [
      { status: 503, json: { error: { code: "unavailable", message: "Try again." } } },
      { status: 409, json: { error: { code: "conflict", message: "The first request still runs." } } },
      { json: fullRun(212, "queued", { repair_pass: 1 }) },
    ],
  });
  const keys = () =>
    stubs.sent
      .filter((s) => s.method === "POST" && s.path === `${API}/runs/run_212:repair`)
      .map((s) => s.request.headers()["idempotency-key"]);
  await page.getByRole("button", { name: "Repair", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Repair this run" });
  const go = dialog.getByRole("button", { name: "Repair", exact: true });
  await go.click();
  await expect(dialog).toContainText("The run was not repaired");
  await expect.poll(() => keys().length).toBe(1);
  await go.click();
  await expect(dialog).toContainText("The first request still runs.");
  await go.click();
  await expect(dialog).toBeHidden();
  expect(keys()).toHaveLength(3);
  expect(keys()[0]).toBeTruthy();
  expect(new Set(keys()).size).toBe(1);
});

test("Repair after a repair whose answer was lost, but which ran, is a new repair", async ({ page }) => {
  const stubs = await open(page, RUN_PAGE, {
    // The lost repair ran and failed again: the run shows its pass once the page asks again.
    [`GET ${API}/runs/run_212`]: [
      { json: fullRun(212, "failed") },
      { json: fullRun(212, "failed", { repair_pass: 1 }) },
    ],
    [`POST ${API}/runs/run_212:repair`]: [
      { status: 503, json: { error: { code: "unavailable", message: "Try again." } } },
      { json: fullRun(212, "queued", { repair_pass: 2 }) },
    ],
  });
  await page.getByRole("button", { name: "Repair", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Repair this run" });
  const go = dialog.getByRole("button", { name: "Repair", exact: true });
  await go.click();
  await expect(dialog).toContainText("The run was not repaired");
  // Back to the tab a minute later: what is stale is read again.
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await expect(page.locator(".jb-set")).toContainText("1 time");
  await go.click();
  await expect(dialog).toBeHidden();
  const keys = stubs.sent
    .filter((s) => s.method === "POST" && s.path === `${API}/runs/run_212:repair`)
    .map((s) => s.request.headers()["idempotency-key"]);
  expect(keys).toHaveLength(2);
  expect(new Set(keys).size).toBe(2);
});

const SESSION_OPEN = {
  status: 409,
  json: {
    error: {
      code: "not_ready",
      message: "A statement of an earlier attempt of this run may still be running.",
      hint: "Repair the run again in a minute. If this stays, set `accept_unfinished`: the old statement may then still finish, next to the repaired task.",
      class: "KRISHIV_JOB_SESSION_OPEN",
      support_id: "s-3",
    },
  },
};

test("Repair refused for a statement that may still run: accepting it is asked for, and only then sent", async ({
  page,
}) => {
  const stubs = await open(page, RUN_PAGE, { [`POST ${API}/runs/run_212:repair`]: SESSION_OPEN });
  await page.getByRole("button", { name: "Repair", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Repair this run" });
  const accept = dialog.getByRole("checkbox", { name: /^Repair without waiting/ });
  const again = dialog.getByRole("button", { name: "Repair", exact: true });
  await expect(again).toBeEnabled();
  await expect(accept).toHaveCount(0);
  await again.click();
  await expect(dialog).toContainText("A statement of an earlier attempt of this run may still be running.");
  await expect(accept).not.toBeChecked();
  await again.click();
  await expect.poll(() => posted(stubs, "/runs/run_212:repair")).toHaveLength(2);
  await expect(again).toBeEnabled();
  await accept.check();
  await again.click();
  await expect
    .poll(() => posted(stubs, "/runs/run_212:repair"))
    .toEqual([{ version: "current" }, { version: "current" }, { version: "current", accept_unfinished: true }]);
  // A dialog opened again starts without the acceptance.
  await expect(again).toBeEnabled();
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await page.getByRole("button", { name: "Repair", exact: true }).click();
  await expect(again).toBeEnabled();
  await expect(accept).toHaveCount(0);
});

test("A run that succeeded offers Repair only for tasks the job gained since", async ({ page }) => {
  const attempts = DAILY.definition.tasks.map((t, i) => ({
    ...RUN_212_TASKS.items[i],
    task_key: t.key,
    state: "succeeded",
    error_class: null,
  }));
  const tasks = [...DAILY.definition.tasks, { key: "report", kind: "sql", statements: ["SELECT 3"] }];
  await open(page, RUN_PAGE, {
    [`GET ${API}/runs/run_212`]: { json: fullRun(212, "succeeded") },
    [`GET ${API}/runs/run_212/tasks`]: { json: { items: attempts } },
    [`GET ${API}/jobs/job_daily_device_stats`]: {
      json: { ...DAILY, current_version: 4, definition: { ...DAILY.definition, tasks } },
    },
    [`GET ${API}/jobs/job_daily_device_stats/versions`]: {
      json: {
        items: [{ number: 3, definition: DAILY.definition, created_at: "2026-11-20T02:00:00Z", created_by: ASHA }],
      },
    },
  });
  await page.getByRole("button", { name: "Repair", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Repair this run" });
  const list = dialog.getByRole("region", { name: "Steps" });
  await expect(list.getByRole("listitem")).toHaveText([
    "report Not run yet",
    "extract Stays as it is",
    "aggregate Stays as it is",
  ]);
  await dialog.getByRole("radio", { name: "Version 3, the one this run started with" }).check();
  await expect(dialog.getByRole("button", { name: "Repair", exact: true })).toBeDisabled();
});

test("The run of a deleted job: the dialogs say nothing can run again, without Retry", async ({ page }) => {
  await open(page, RUN_PAGE, {
    [`GET ${API}/jobs/job_daily_device_stats`]: {
      status: 404,
      json: { error: { code: "not_found", message: "Not found.", support_id: "s-3" } },
    },
  });
  for (const [button, title, action] of [
    ["Repair", "Repair this run", "Repair"],
    ["Replay from a step", "Replay run run_212", "Start the replay"],
  ] as const) {
    if (button !== "Repair" && !REPLAY_SERVED) continue;
    await page.getByRole("button", { name: button, exact: true }).click();
    const dialog = page.getByRole("dialog", { name: title });
    await expect(dialog).toContainText("This run's job was deleted, so nothing can be run again.");
    await expect(dialog.getByRole("button", { name: /try again|retry/i })).toHaveCount(0);
    await expect(dialog.getByRole("button", { name: action, exact: true })).toBeDisabled();
    await page.keyboard.press("Escape");
    await expect(dialog).toBeHidden();
  }
});

test("Replay from a task: what runs and what keeps its result, then a link to the new run", async ({ page }) => {
  test.skip(!REPLAY_SERVED, "the server has no replay route yet");
  const replayed = fullRun(214, "succeeded", { replay_of: "run_212", trigger_kind: "manual" });
  const stubs = await open(page, RUN_PAGE, {
    [`POST ${API}/runs/run_212:replay`]: { status: 202, json: replayed },
    [`GET ${API}/runs/run_214`]: { json: replayed },
    [`GET ${API}/runs/run_214/tasks`]: {
      json: { items: [{ ...RUN_212_TASKS.items[0], state: "succeeded", error_class: null, replayed: true }] },
    },
  });
  await page.getByRole("button", { name: "Replay from a step" }).click();
  const dialog = page.getByRole("dialog", { name: "Replay run run_212" });
  const from = dialog.getByLabel("Start at step");
  await expect(from).toHaveValue("extract"); // the task that failed
  await from.selectOption("aggregate");
  await expect(dialog.getByRole("definition")).toHaveText(["aggregate", "extract"]);
  await expect(dialog.getByRole("term")).toHaveText(["Runs", "Keeps its result from this run"]);
  await dialog.getByRole("button", { name: "Start the replay" }).click();
  await page.getByRole("link", { name: "Open run run_214" }).click();
  await expect(page.locator(".jb-set")).toContainText("run_214");
  expect(posted(stubs, "/runs/run_212:replay")).toEqual([{ from_task: "aggregate" }]);
  // The new run names the one it replays, marks the kept result, and has nothing to repair.
  await expect(page.getByRole("link", { name: "run_212" })).toHaveAttribute("href", RUN_PAGE);
  await page.getByRole("list", { name: "Steps" }).getByRole("link", { name: "extract" }).click();
  await expect(page.getByRole("region", { name: "Step extract", exact: true })).toContainText(
    "Result kept from the replayed run",
  );
  await expect(page.getByRole("button", { name: "Repair", exact: true })).toHaveCount(0);
  await expect(page.getByText("Replay queued")).toHaveCount(0);
});

test("the open Repair and Replay dialogs fit every screen size, light and dark", async ({ page }) => {
  // Three dialogs, each in both themes at every size with axe: more than one test's usual time.
  test.setTimeout(120_000);
  const tasks = [...DAILY.definition.tasks, { key: "report", kind: "sql", statements: ["SELECT 3"] }];
  const changed = { ...DAILY, current_version: 4, definition: { ...DAILY.definition, tasks } };
  await open(page, RUN_PAGE, {
    [`GET ${API}/jobs/job_daily_device_stats`]: { json: changed },
    [`POST ${API}/runs/run_212:repair`]: SESSION_OPEN,
  });
  await page.getByRole("button", { name: "Repair", exact: true }).click();
  const repair = page.getByRole("dialog", { name: "Repair this run" });
  await expect(repair.getByRole("radio")).toHaveCount(2);
  await expect(repair.getByRole("listitem")).toHaveCount(3);
  await fitsEverywhere(page, repair, { modal: true });
  // The longest form of the dialog: refused, with the acceptance to tick.
  await repair.getByRole("button", { name: "Repair", exact: true }).click();
  await expect(repair.getByRole("checkbox")).toBeVisible();
  await fitsEverywhere(page, repair, { modal: true });
  await repair.getByRole("button", { name: "Cancel" }).click();

  if (!REPLAY_SERVED) return;
  await page.getByRole("button", { name: "Replay from a step" }).click();
  const replay = page.getByRole("dialog", { name: "Replay run run_212" });
  await replay.getByLabel("Start at step").selectOption("aggregate");
  await fitsEverywhere(page, replay, { modal: true });
});

const backfill = (state: string, runs: Record<string, number>) => ({
  id: "bf_nov",
  job_id: "job_daily_device_stats",
  state,
  start: "2026-10-31T18:30:00Z",
  end: "2026-11-25T18:30:00Z",
  step: "1d",
  time_zone: "Asia/Kolkata",
  max_concurrency: 2,
  skip_succeeded: true,
  succeeded_steps: 3,
  runs: { queued: 0, running: 0, succeeded: 0, failed: 0, cancelled: 0, ...runs },
  created_at: "2026-11-28T17:21:00Z",
  started_at: "2026-11-28T17:21:00Z",
  operation_id: "op_backfill",
});
const backfillPlan = (runs: number) => ({
  runs,
  steps_total: 25,
  succeeded_steps: 3,
  succeeded_step_starts: ["2026-10-31T18:30:00Z", "2026-11-01T18:30:00Z", "2026-11-02T18:30:00Z"],
  steps_without_fire: 0,
  fire_match: "used",
  estimate: { duration_seconds: 2640, basis_runs: 5 },
});
const BACKFILL = `POST ${API}/jobs/job_daily_device_stats:backfill`;
const BACKFILLS = `GET ${API}/jobs/job_daily_device_stats/backfills`;
const backfillRun = (i: number, state: string) =>
  fullRun(300 + i, state, {
    trigger_kind: "backfill",
    fire_time: new Date(Date.UTC(2026, 9, 31 + i, 18, 30)).toISOString(),
    ...(state === "queued" ? { started_at: null, ended_at: null } : state === "running" ? { ended_at: null } : {}),
  });

const openBackfill = async (page: Page) => {
  await page.getByRole("button", { name: "More actions: daily_device_stats" }).click();
  await page.getByRole("menuitem", { name: "Backfill" }).click();
};

test("a Backfill dialog whose code does not load says so, and the next press tries again", async ({ page }) => {
  test.skip(!BACKFILL_SERVED, "the server has no backfill routes yet");
  const isChunk = (url: URL) => url.pathname.startsWith("/_app/immutable/") && url.pathname.endsWith(".js");
  const loaded = new Set<string>();
  let failing = false;
  await page.route(isChunk, (route) => {
    const path = new URL(route.request().url()).pathname;
    if (!failing) loaded.add(path);
    return loaded.has(path) ? route.continue() : route.abort();
  });
  await open(page, "/w/acme/jobs/daily_device_stats", {
    ...DETAIL,
    [BACKFILL]: { json: backfillPlan(22) },
    [BACKFILLS]: { json: { items: [] } },
  });
  await expect(page.getByRole("button", { name: "More actions: daily_device_stats" })).toBeVisible();
  failing = true;
  await openBackfill(page);
  const failed = page.getByRole("heading", { name: "This part of the page did not load" });
  await expect(failed).toBeVisible();
  failing = false;
  await openBackfill(page);
  await expect(page.getByRole("dialog", { name: "Backfill daily_device_stats" })).toBeVisible();
  await expect(failed).toHaveCount(0);
});

test("Backfill 25 days: the plan first, then the runs; the days that succeeded are skipped", async ({ page }) => {
  test.skip(!BACKFILL_SERVED, "the server has no backfill routes yet");
  const overrides: Overrides = {
    ...DETAIL,
    [BACKFILL]: { json: backfillPlan(22) },
    [BACKFILLS]: { json: { items: [] } },
  };
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats", overrides);
  await openBackfill(page);
  const dialog = page.getByRole("dialog", { name: "Backfill daily_device_stats" });
  // The seven days that ended yesterday in the job's zone.
  await expect(dialog.getByLabel("First day")).toHaveValue("2026-11-21");
  await expect(dialog.getByLabel("Last day")).toHaveValue("2026-11-27");
  await expect(dialog).toContainText("Days are counted in Asia/Kolkata.");
  await dialog.getByLabel("First day").fill("2026-11-01");
  await dialog.getByLabel("Last day").fill("2026-11-25");
  const skip = dialog.getByRole("checkbox", { name: "Skip 3 that already succeeded" });
  await expect(skip).toBeChecked();
  await expect(dialog).toContainText("22 runs. Takes about 44 minutes.");
  await expect(dialog.getByRole("button", { name: "Start 22 runs" })).toBeEnabled();

  overrides[BACKFILL] = { json: backfillPlan(25) };
  await skip.focus();
  await skip.uncheck();
  await expect(dialog.getByRole("button", { name: "Start 25 runs" })).toBeEnabled();
  await expect(skip).toBeFocused();
  overrides[BACKFILL] = { json: backfillPlan(22) };
  await skip.check();
  await expect(dialog.getByRole("button", { name: "Start 22 runs" })).toBeEnabled();

  overrides[BACKFILL] = { status: 202, json: { operation_id: "op_backfill" } };
  overrides[BACKFILLS] = { json: { items: [backfill("running", { queued: 20, running: 2 })] } };
  await dialog.getByRole("button", { name: "Start 22 runs" }).click();
  await expect(dialog).toBeHidden();
  await expect(page.getByRole("status").filter({ hasText: "Backfill started: 22 runs." })).toBeVisible();
  await expect(page.getByRole("region", { name: "Backfill Nov 1, 2026 to Nov 25, 2026", exact: true })).toBeVisible();
  const sent = posted(stubs, "/jobs/job_daily_device_stats:backfill") as Record<string, unknown>[];
  expect(sent.at(-1)).toEqual({
    start: "2026-10-31T18:30:00Z",
    end: "2026-11-25T18:30:00Z",
    step: "1d",
    max_concurrency: 2,
    skip_succeeded: true,
    dry_run: false,
  });
  expect(sent.filter((s) => s.dry_run === false)).toHaveLength(1);
});

test("Backfill: a refused range says why under the dates; wrong fields ask nothing", async ({ page }) => {
  test.skip(!BACKFILL_SERVED, "the server has no backfill routes yet");
  const message = "The range has 43,800 steps; the most is 10,000.";
  const overrides: Overrides = {
    ...DETAIL,
    [BACKFILL]: {
      status: 400,
      json: { error: { code: "invalid_argument", message, class: "KRISHIV_JOB_BACKFILL_TOO_LARGE" } },
    },
    [BACKFILLS]: { json: { items: [] } },
  };
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats", overrides);
  await openBackfill(page);
  const dialog = page.getByRole("dialog", { name: "Backfill daily_device_stats" });
  await dialog.getByLabel("One run for").selectOption("hour");
  await expect(dialog.getByRole("alert").filter({ hasText: message })).toBeVisible();
  await expect(dialog.getByRole("button", { name: "Backfill" })).toBeDisabled();

  await dialog.getByLabel("Last day").fill("2026-11-01");
  await expect(dialog).toContainText("The last day is before the first day.");
  await dialog.getByLabel("Last day").fill("2026-11-27");
  await expect(dialog.getByRole("alert").filter({ hasText: message })).toBeVisible();
  const asked = posted(stubs, "/jobs/job_daily_device_stats:backfill").length;
  await dialog.getByLabel("Runs at the same time").fill("51");
  await expect(dialog).toContainText("Enter a whole number from 1 to 50.");
  await expect(dialog.getByRole("button", { name: "Backfill" })).toBeDisabled();
  expect(posted(stubs, "/jobs/job_daily_device_stats:backfill")).toHaveLength(asked);
});

test("a backfill's progress: failed and running first; stopping keeps the running runs", async ({ page }) => {
  test.skip(!BACKFILL_SERVED, "the server has no backfill routes yet");
  const runs = [
    backfillRun(1, "queued"),
    backfillRun(2, "running"),
    backfillRun(3, "running"),
    backfillRun(4, "succeeded"),
    backfillRun(5, "failed"),
  ];
  const overrides: Overrides = {
    ...DETAIL,
    [BACKFILLS]: { json: { items: [backfill("running", { queued: 10, running: 2, succeeded: 9, failed: 1 })] } },
    [`GET ${API}/runs`]: { json: { items: runs } },
    [`POST ${API}/backfills/bf_nov:cancel`]: {
      json: backfill("stopping", { running: 2, succeeded: 9, failed: 1, cancelled: 10 }),
    },
  };
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats", overrides);
  const panel = page.getByRole("region", { name: "Backfill Nov 1, 2026 to Nov 25, 2026", exact: true });
  const said = panel.locator("p[role=status]");
  await expect(panel).toContainText("10 of 22 runs are over");
  await expect(said).toHaveText("About 24 minutes left."); // 10 runs took 20 minutes, 12 to go
  await expect(panel).toContainText("lets the 2 running runs finish");
  const states = panel
    .getByRole("row")
    .getByRole("cell")
    .filter({ hasText: /^\s*(Failed|Running|Queued|Succeeded)\s*$/ });
  await expect(states).toHaveText([/Failed/, /Running/, /Running/, /Queued/, /Succeeded/]);
  await expect(panel.getByRole("link", { name: "run_305" })).toHaveAttribute("href", /\/runs\/run_305$/);

  const stopping = backfill("stopping", { running: 2, succeeded: 9, failed: 1, cancelled: 10 });
  overrides[BACKFILLS] = { json: { items: [stopping] } };
  await panel.getByRole("button", { name: "Stop queued runs" }).click();
  await expect(said).toHaveText("Stopping: 2 running runs finish.");
  await expect(panel.getByRole("button", { name: "Stop queued runs" })).toHaveCount(0);
  expect(posted(stubs, "/backfills/bf_nov:cancel")).toEqual([{ force: false }]);

  // It ends while the page is open: its last state stays.
  overrides[BACKFILLS] = { json: { items: [backfill("stopped", { succeeded: 11, failed: 1, cancelled: 10 })] } };
  await expect(said).toHaveText("Stopped.", { timeout: 15_000 });
});

test("the Backfill dialog and a backfill's progress fit every screen size, light and dark", async ({ page }) => {
  test.skip(!BACKFILL_SERVED, "the server has no backfill routes yet");
  test.slow();
  const appends = [{ key: "load", kind: "sql", statements: ["INSERT INTO daily SELECT 1"] }];
  await open(page, "/w/acme/jobs/daily_device_stats", {
    [`GET ${API}/jobs/daily_device_stats`]: {
      json: { ...DAILY, definition: { ...DAILY.definition, tasks: appends } },
    },
    [BACKFILL]: { json: { ...backfillPlan(22), steps_without_fire: 2 } },
    [BACKFILLS]: { json: { items: [backfill("running", { queued: 10, running: 2, succeeded: 9, failed: 1 })] } },
    [`GET ${API}/runs`]: { json: { items: [1, 2, 3, 4].map((i) => backfillRun(i, i > 2 ? "failed" : "running")) } },
  });
  const panel = page.getByRole("region", { name: "Backfill Nov 1, 2026 to Nov 25, 2026", exact: true });
  await fitsEverywhere(page, panel);
  await openBackfill(page);
  const dialog = page.getByRole("dialog", { name: "Backfill daily_device_stats" });
  await expect(dialog).toContainText("These steps add rows with INSERT INTO: load.");
  await expect(dialog.getByRole("button", { name: "Start 22 runs" })).toBeEnabled();
  await fitsEverywhere(page, dialog, { modal: true });

  // On a screen too low for it the middle scrolls, and the button stays in sight.
  await page.setViewportSize({ width: 640, height: 360 });
  await expect(dialog.getByRole("heading", { name: "Backfill daily_device_stats" })).toBeInViewport({ ratio: 1 });
  await expect(dialog.getByRole("button", { name: "Start 22 runs" })).toBeInViewport({ ratio: 1 });
  await dialog.getByText("Scheduled runs go first.").scrollIntoViewIfNeeded();
  await expect(dialog.getByText("Scheduled runs go first.")).toBeInViewport();
});

test("an unknown run says so and links back to its job", async ({ page }) => {
  await open(page, "/w/acme/jobs/daily_device_stats/runs/run_9", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs/run_9": {
      status: 404,
      json: { error: { code: "not_found", message: "no such run", support_id: "s-1" } },
    },
  });
  await expect(page.getByRole("heading", { level: 1, name: "No such run" })).toBeVisible();
  await expect(page.getByRole("link", { name: "daily_device_stats" }).last()).toHaveAttribute(
    "href",
    "/w/acme/jobs/daily_device_stats",
  );
});

// Schedule: `GET …/jobs/fires` for the next 7 days, in the person's zone.

const planned = (name: string, fire_time: string, local_time: string, extra: Record<string, unknown> = {}) => ({
  job_id: `job_${name}`,
  job_name: name,
  trigger_id: `trg_${name}`,
  time_zone: "Europe/Berlin",
  overlap_policy: "skip",
  paused: false,
  dst: "none",
  fire_time,
  local_time,
  ...extra,
});

test("the schedule: seven days from today, a paused job greyed, last states, a link to the job", async ({ page }) => {
  const stubs = await open(page, "/w/acme/jobs");
  await page.getByRole("button", { name: "More actions: Jobs" }).click();
  await expect(page.getByRole("menuitem")).toHaveText(["Pipelines", "Schedule", "Projects"]);
  await page.getByRole("menuitem", { name: "Schedule" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/schedule$/);
  const week = page.getByRole("region", { name: "Scheduled runs by day and hour" });
  await expect(week.getByRole("columnheader")).toHaveCount(8); // the hour and seven days
  await expect(week.getByRole("columnheader").nth(1)).toContainText("Today");
  const daily = week.getByRole("listitem").filter({ hasText: "daily_device_stats" });
  await expect(daily).toContainText("02:00 AM");
  await expect(daily).toContainText(/Last run\s+Failed/);
  await expect(week.getByRole("listitem").filter({ hasText: "weekly_export" })).toContainText("Paused");
  const asked = stubs.sent
    .map((s) => new URL(s.request.url()))
    .filter((u) => u.searchParams.get("page_size") === "1000");
  const ranges = asked.map((u) => Date.parse(u.searchParams.get("to")!) - Date.parse(u.searchParams.get("from")!));
  expect(ranges).toContain(7 * 86_400_000);
  await daily.getByRole("link").click();
  await expect(page).toHaveURL(/\/jobs\/job_daily_device_stats$/);
});

test("nothing scheduled in the next 7 days", async ({ page }) => {
  await open(page, "/w/acme/jobs/schedule", { [`GET ${API}/jobs/fires`]: { json: { from_used: NOW, items: [] } } });
  await expect(page.getByRole("heading", { name: "Nothing scheduled in the next 7 days" })).toBeVisible();
});

test("more than 1,000 runs: the page reads on by itself, up to 12 pages, then when asked", async ({ page }) => {
  const overrides: Overrides = {
    [`GET ${API}/jobs/fires`]: {
      json: {
        from_used: NOW,
        items: [planned("early", "2026-11-29T02:00:00Z", "2026-11-29T03:00:00+01:00")],
        next_page_token: "p2",
      },
    },
  };
  const stubs = await open(page, "/w/acme/jobs/schedule", overrides);
  const week = page.getByRole("region", { name: "Scheduled runs by day and hour" });
  const reads = () =>
    stubs.sent.filter((s) => new URL(s.request.url()).searchParams.get("page_size") === "1000").length;
  // The day is not read to its end, so its count is a least one.
  await expect(week.getByRole("listitem")).toContainText("At least 12 times, from 02:00 AM");
  await expect(page.getByText("Shown up to")).toBeVisible();
  await expect(week.getByText("Not shown yet")).not.toHaveCount(0);
  expect(reads()).toBe(12);
  overrides[`GET ${API}/jobs/fires`] = {
    json: { from_used: NOW, items: [planned("late", "2026-12-02T02:00:00Z", "2026-12-02T03:00:00+01:00")] },
  };
  await page.getByRole("button", { name: "Show later runs" }).click();
  await expect(week.getByRole("link", { name: "late" })).toBeVisible();
  await expect(week.getByRole("listitem").first()).toContainText("12 times, from 02:00 AM");
  await expect(week.getByText("At least")).toHaveCount(0);
  await expect(page.getByText("Shown up to")).toHaveCount(0);
  await expect(week.getByText("Not shown yet")).toHaveCount(0);
  expect(reads()).toBe(13);
});

test("a job named as one of the console's pages opens by its id", async ({ page }) => {
  await open(page, "/w/acme/jobs/schedule", {
    [`GET ${API}/jobs/fires`]: {
      json: { from_used: NOW, items: [planned("schedule", "2026-11-29T02:00:00Z", "2026-11-29T03:00:00+01:00")] },
    },
  });
  const week = page.getByRole("region", { name: "Scheduled runs by day and hour" });
  await expect(week.getByRole("link", { name: "schedule" })).toHaveAttribute("href", "/w/acme/jobs/job_schedule");
});

test.describe("across a change of the clocks", () => {
  test.use({ timezoneId: "Europe/Berlin" });

  test("each run shows once, at its local time, and the day is marked", async ({ page }) => {
    await page.clock.setFixedTime(new Date("2026-10-24T10:00:00Z"));
    const stubs = await stubApi(page, {
      [`GET ${API}/jobs/fires`]: {
        json: {
          from_used: "2026-10-24T10:00:00Z",
          items: [
            planned("nightly", "2026-10-25T00:30:00Z", "2026-10-25T02:30:00+02:00", { dst: "overlap_first" }),
            planned("nightly", "2026-10-26T01:30:00Z", "2026-10-26T02:30:00+01:00"),
          ],
        },
      },
    });
    await page.goto("/w/acme/jobs/schedule");
    await stubs.settled();
    const week = page.getByRole("region", { name: "Scheduled runs by day and hour" });
    await expect(week.getByRole("columnheader").nth(2)).toContainText("Clocks go back");
    await expect(week.getByText("Clocks go back")).toHaveCount(1);
    const runs = week.getByRole("listitem");
    await expect(runs).toHaveCount(2);
    await expect(runs.nth(0)).toContainText("02:30 AM");
    await expect(runs.nth(0)).toContainText("First of two");
    await expect(runs.nth(1)).toContainText("02:30 AM");
    await expect(runs.nth(1)).not.toContainText("First of two");
  });

  test("in the profile's zone, which is not the browser's", async ({ page }) => {
    // New York's clocks go back on 1 November, a week after Berlin's.
    await page.clock.setFixedTime(new Date("2026-10-31T02:00:00Z")); // still 30 October in New York
    const stubs = await stubApi(page, {
      "GET /api/v1/me": { json: { ...ME, time_zone: "America/New_York" } },
      [`GET ${API}/jobs/fires`]: {
        json: {
          from_used: "2026-10-31T02:00:00Z",
          items: [
            planned("nightly", "2026-11-01T03:30:00Z", "2026-11-01T04:30:00+01:00"),
            planned("nightly", "2026-11-02T03:30:00Z", "2026-11-02T04:30:00+01:00"),
          ],
        },
      },
    });
    await page.goto("/w/acme/jobs/schedule");
    await stubs.settled();
    await page.getByRole("button", { name: "Help: Schedule" }).click();
    await expect(page.getByText("Next 7 days, times in America/New_York")).toBeVisible();
    await page.keyboard.press("Escape");
    const week = page.getByRole("region", { name: "Scheduled runs by day and hour" });
    await expect(week.getByRole("columnheader").nth(1)).toContainText("Fri, Oct 30");
    await expect(week.getByRole("columnheader").nth(3)).toContainText("Clocks go back");
    // 23:30 the evening before while New York is at -4, 22:30 once it is at -5.
    await expect(week.getByRole("row").nth(1)).toContainText("10:00 PM");
    const runs = week.getByRole("listitem");
    await expect(runs.nth(0)).toContainText("10:30 PM");
    await expect(runs.nth(1)).toContainText("11:30 PM");
    await expect(runs.nth(1)).toContainText("04:30 in Europe/Berlin");
    const asked = stubs.sent
      .map((s) => new URL(s.request.url()).searchParams)
      .findLast((q) => q.has("page_size", "1000"));
    expect(asked?.get("from")).toBe("2026-10-30T04:00:00.000Z");
    expect(asked?.get("to")).toBe("2026-11-06T05:00:00.000Z");
  });

  test("on a phone: one day at a time", async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await page.clock.setFixedTime(new Date("2027-03-27T10:00:00Z"));
    const stubs = await stubApi(page, {
      [`GET ${API}/jobs/fires`]: {
        json: {
          from_used: "2027-03-27T10:00:00Z",
          items: [
            planned("nightly", "2027-03-28T01:00:00Z", "2027-03-28T03:00:00+02:00", {
              dst: "gap_moved",
              asked_local_time: "2027-03-28T02:30:00",
            }),
          ],
        },
      },
    });
    await page.goto("/w/acme/jobs/schedule");
    await stubs.settled();
    await expect(page.getByText("No scheduled runs")).not.toHaveCount(0);
    await page.getByLabel("Day", { exact: true }).selectOption({ label: "Sun, Mar 28: Runs: 1" });
    const sunday = page.getByRole("region", { name: /Sun, Mar 28/ });
    await expect(sunday).toContainText("Clocks go forward");
    await expect(sunday.getByRole("listitem")).toContainText("03:00 AM");
    await expect(sunday.getByRole("listitem")).toContainText("Moved from 02:30");
    await expect(page.locator(".jb-day")).toHaveCount(1);
  });
});

// The job's page fills the main area, and keeps that width when "Run now" asks for parameters; the notice after it
// is a box as wide as the page, not a line of text.
test("a job's page keeps its width when Run now asks for parameters", async ({ page }) => {
  await page.setViewportSize({ width: 1920, height: 1080 });
  const job = { ...DAILY, definition: { ...DAILY.definition, parameters: { day: "today" } } };
  await open(page, "/w/acme/jobs/job_daily_device_stats", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats": { json: job },
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats:run": {
      status: 202,
      json: fullRun(213, "queued"),
    },
  });
  const width = async (selector: string) => (await page.locator(selector).boundingBox())?.width;
  await expect(page.getByRole("button", { name: "Run now" })).toBeVisible();
  const before = await width(".k-page");
  // What the menu and the two sections leave.
  expect(before).toBeGreaterThan(1200);
  await page.getByRole("button", { name: "Run now" }).click();
  const form = page.getByRole("form", { name: "Parameters of this run" });
  await expect(form).toBeVisible();
  expect(await width(".k-page")).toBe(before);
  await form.getByRole("button", { name: "Start the run" }).click();
  await expect(page.getByRole("status").filter({ hasText: "queued" })).toHaveText(
    "A new run is queued. Open the new run",
  );
  expect(await width("p.k-callout")).toBe(await width(".k-page-head"));
});

test("a job named with slashes opens by its id; Run now asks for its parameters and sends the changed ones", async ({
  page,
}) => {
  const odd = {
    ...DAILY,
    name: "/etl/new",
    recent_runs: undefined,
    definition: { ...DAILY.definition, parameters: { day: "today", region: "eu" } },
  };
  const stubs = await open(page, "/w/acme/jobs", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs": { json: { items: [odd] } },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats": { json: odd },
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats:run": {
      status: 202,
      json: fullRun(213, "queued"),
    },
  });
  await page.getByRole("link", { name: "/etl/new" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("/etl/new");
  await page.getByRole("button", { name: "Run now" }).click();
  const form = page.getByRole("form", { name: "Parameters of this run" });
  await expect(form.getByLabel("region")).toHaveValue("eu");
  await form.getByLabel("day").fill("2026-11-27");
  await form.getByRole("button", { name: "Start the run" }).click();
  await expect(page.getByRole("status").filter({ hasText: "queued" })).toHaveText(
    "A new run is queued. Open the new run",
  );
  await expect(form).toHaveCount(0);
  const post = stubs.sent.find((s) => s.method === "POST" && s.path.endsWith(":run"));
  expect(post?.request.postDataJSON()).toEqual({ parameters: { day: "2026-11-27", region: "eu" } });
});

test("when a run ends, its attempts are read once more, every page of them", async ({ page }) => {
  const at = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs/run_213";
  const running = fullRun(213, "running", { ended_at: null });
  const first = { ...RUN_212_TASKS.items[0], state: "running", ended_at: null, error_class: null };
  const overrides: Overrides = {
    ...DETAIL,
    [`GET ${at}`]: { json: running },
    [`GET ${at}/tasks`]: { json: { items: [first] } },
  };
  await page.clock.install({ time: new Date(NOW) });
  await stubApi(page, overrides);
  let pages = false;
  await page.route(`**${at}/tasks*`, async (route) => {
    if (!pages) return route.fallback();
    const second = new URL(route.request().url()).searchParams.get("page_token") === "p2";
    await route.fulfill({
      json: second ? { items: [RUN_212_TASKS.items[1]] } : { items: [RUN_212_TASKS.items[0]], next_page_token: "p2" },
    });
  });
  await page.goto("/w/acme/jobs/job_daily_device_stats/runs/run_213?task=extract");
  await expect(page.getByRole("list", { name: "Steps" }).getByRole("link", { name: "extract" })).toBeVisible();
  pages = true;
  overrides[`GET ${at}`] = { json: fullRun(213, "failed") };
  await page.clock.runFor(10_000);
  await expect(page.getByRole("region", { name: "Step extract", exact: true })).toContainText(
    "Attempt 2, failed after 2 minutes",
  );
  await expect(page.getByRole("region", { name: "Step extract", exact: true }).getByRole("listitem")).toHaveCount(2);
});

test("a job read by its name does not come back after the right to its workspace is lost", async ({ page }) => {
  const named = `/w/acme/jobs/${DAILY.name}`;
  const overrides: Overrides = {
    [`GET ${WS}/jobs/${DAILY.name}`]: { json: DAILY },
    [`GET ${WS}/jobs`]: { json: { items: [DAILY] } },
  };
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(named);
  await expect(page.locator(".jb-set")).toBeVisible();
  await stubs.settled();
  const REFUSED = { status: 403, json: { error: { code: "forbidden", message: "You may not read this." } } };
  for (const at of [`/${DAILY.name}`, `/${DAILY.id}`, ""]) overrides[`GET ${WS}/jobs${at}`] = REFUSED;
  overrides[`GET ${WS}/runs`] = REFUSED;
  await page.locator(`a[href="/w/acme/jobs/${DAILY.id}"]`).first().click();
  await expect(page.getByRole("main").getByText("You may not read this.").first()).toBeVisible();
  await stubs.settled();
  // Nothing old shows while the page gone back to is read.
  const shown = await page.evaluate(async () => {
    let seen = false;
    const look = () => (seen ||= document.querySelector(".jb-set") !== null);
    new MutationObserver(look).observe(document.body, { childList: true, subtree: true });
    history.back();
    await new Promise((done) => setTimeout(done, 1_500));
    return seen;
  });
  expect(shown).toBe(false);
  await expect(page).toHaveURL(new RegExp(`${named}$`));
  await expect(page.getByRole("main").getByText("You may not read this.").first()).toBeVisible();
});

for (const at of ["?tab=settings", "?tab=tasks", "", "/runs/run_212"])
  test(`a list refused beside a job's page that may still be read does not break the page: ${at || "overview"}`, async ({
    page,
  }) => {
    const overrides: Overrides = { [`GET ${WS}/jobs`]: { json: { items: [DAILY] } } };
    await page.clock.setFixedTime(new Date(NOW));
    const stubs = await stubApi(page, overrides);
    await page.goto(`/w/acme/jobs/${DAILY.id}${at}`);
    const title = page.getByRole("heading", { level: 1 });
    await expect(title).toBeVisible();
    // Until the job or the run is read, its id from the address is in the title.
    await expect(title).not.toContainText(at.startsWith("/runs") ? "run_212" : DAILY.id);
    await stubs.settled();
    const before = await title.textContent();
    // A job's tabs show it only by the way to the whole list, in the list beside the page.
    const noList = page.locator(".jb-side").getByRole("link", { name: "All jobs", exact: true });
    await expect(page.locator(".jb-side")).toBeVisible();
    await expect(noList).toHaveCount(0);
    const refused = { status: 403, json: { error: { code: "forbidden", message: "You may not read this." } } };
    for (const list of ["jobs", "runs", "jobs/fires"]) overrides[`GET ${WS}/${list}`] = refused;
    await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
    await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
    await expect((at.startsWith("/runs") ? page.getByText("You may not read this.") : noList).first()).toBeVisible();
    await stubs.settled();
    await expect(title).toHaveText(before ?? "");
    await expect(title).toHaveCount(1);
  });
