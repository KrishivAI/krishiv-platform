// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Jobs against the server's `GET …/jobs` shapes, its `failing=` filter and `GET …/jobs/fires`,
// with the last 10 runs the console proposes: the task "find jobs failing twice this week" and the states (none yet,
// none failing, paused).
import { expect, test, type Page } from "@playwright/test";
import { DAILY, fullRun, job, JOB_RUNS, NOW, RUN_212_TASKS, stubApi, type Overrides } from "./stubs";

const ASHA = { kind: "person", id: "usr_asha", name: "Asha Rao" };

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

test("jobs with their last runs; find the ones failing this week", async ({ page }) => {
  const stubs = await open(page, "/w/acme/jobs");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Jobs");
  const grid = page.getByRole("region", { name: "List of jobs" });
  const daily = grid.getByRole("row").filter({ hasText: "daily_device_stats" });
  await expect(daily.getByRole("list", { name: "Last 3 runs, newest first: Failed, Failed, Succeeded" })).toBeVisible();
  await expect(daily).toContainText("Failed");
  await expect(daily).toContainText("Asha Rao");
  const paused = grid.getByRole("row").filter({ hasText: "weekly_export" });
  await expect(paused).toContainText("Paused");
  await expect(paused).toContainText("No runs yet");
  await expect(paused).toContainText("Not scheduled");
  await expect(daily).toContainText("Nov 29, 02:00 AM");

  await page.getByLabel("Last run failed").check();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\?failing=1$/);
  await expect(grid.getByRole("row")).toHaveCount(2); // the header and daily_device_stats
  await expect(grid).not.toContainText("orders_rollup");
  expect(
    stubs.sent.some(
      (s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs" && s.request.url().includes("failing=true"),
    ),
  ).toBe(true);
});

test("a schedule with no fire in the 31 days the server lists says so", async ({ page }) => {
  await open(page, "/w/acme/jobs", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs": { json: { items: [job("yearly", ["succeeded"])] } },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/fires": { json: { from_used: NOW, items: [] } },
  });
  await expect(page.getByRole("row").filter({ hasText: "yearly" })).toContainText("More than 31 days away");
});

test("a server that sends no recent runs: the list does not claim there were none", async ({ page }) => {
  const unknown = { ...job("nightly", ["succeeded"]), recent_runs: undefined };
  await open(page, "/w/acme/jobs", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs": { json: { items: [unknown] } },
  });
  const row = page.getByRole("row").filter({ hasText: "nightly" });
  await expect(row.getByRole("cell").nth(1)).toHaveText("—");
  await expect(row).not.toContainText("No runs yet");
});

test("no jobs yet", async ({ page }) => {
  await open(page, "/w/acme/jobs", { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs": { json: { items: [] } } });
  await expect(page.getByRole("heading", { name: "No jobs yet" })).toBeVisible();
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
  await expect(page.getByRole("region", { name: "List of jobs" })).toContainText("ok");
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
  await expect(page.getByText("Version 3")).toBeVisible();
  const runs = page.getByRole("region", { name: "Runs of this job" });
  await expect(runs.getByRole("row").filter({ hasText: "run_212" })).toContainText("Failed");
  await expect(runs.getByRole("row").filter({ hasText: "run_211" })).toContainText("Manual");
  await expect(runs.getByRole("row").filter({ hasText: "run_212" })).toContainText("4 min 2 s");
  expect(
    stubs.sent.some(
      (s) =>
        s.method === "GET" &&
        s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs" &&
        s.request.url().includes("job=job_daily_device_stats"),
    ),
  ).toBe(true);

  await page.getByRole("button", { name: "Run now" }).click();
  await expect(page.getByRole("status")).toHaveText("Run run_213 queued.");
  const post = stubs.sent.find((s) => s.method === "POST" && s.path.endsWith("/jobs/job_daily_device_stats:run"));
  expect(post?.request.headers()["idempotency-key"]).toMatch(/^[0-9a-f-]{36}$/);

  await page.getByRole("tab", { name: "Tasks" }).click();
  const tasks = page.getByRole("region", { name: "Tasks of this job" });
  await expect(tasks.getByRole("row").filter({ hasText: "aggregate" })).toContainText("extract");
  await expect(tasks.getByRole("row").filter({ hasText: "extract" }).first()).toContainText("Statements: 2");

  await page.getByRole("tab", { name: "Tasks" }).press("ArrowRight");
  await expect(page.getByRole("tab", { name: "Triggers" })).toBeFocused();
  await expect(page.getByRole("tabpanel")).toContainText("Cron 0 2 * * * in Asia/Kolkata.");

  await page.getByRole("tab", { name: "Code" }).click();
  await expect(page.getByLabel("The job's definition")).toContainText('"key": "aggregate"');
});

test("Pause and Resume answer with the job; a refused pause says so", async ({ page }) => {
  const overrides: Overrides = {
    ...DETAIL,
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/daily_device_stats:pause": { json: { ...DAILY, paused: true } },
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/daily_device_stats:resume": { json: DAILY },
  };
  // stubApi reads this object on each call, so a later answer is set by changing it.
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page, overrides);
  await page.goto("/w/acme/jobs/daily_device_stats");
  await page.getByRole("button", { name: "Pause" }).click();
  await expect(page.getByRole("button", { name: "Resume" })).toBeVisible();
  await page.getByRole("tab", { name: "Triggers" }).click();
  await expect(page.getByText("Paused: the schedule starts no runs")).toBeVisible();
  await page.getByRole("button", { name: "Resume" }).click();
  await expect(page.getByRole("button", { name: "Pause" })).toBeVisible();

  overrides["POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/daily_device_stats:pause"] = {
    status: 403,
    json: { error: { code: "permission_denied", message: "You cannot pause this job.", support_id: "req_1" } },
  };
  await page.getByRole("button", { name: "Pause" }).click();
  await expect(page.getByText("The job could not be paused")).toBeVisible();
});

test("versions of a job; an unknown job says so", async ({ page }) => {
  await open(page, "/w/acme/jobs/daily_device_stats", {
    ...DETAIL,
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/daily_device_stats/versions": {
      json: {
        items: [
          { number: 3, definition: DAILY.definition, created_at: "2026-11-27T10:00:00Z", created_by: ASHA },
          { number: 2, definition: DAILY.definition, created_at: "2026-11-20T10:00:00Z", created_by: ASHA },
        ],
      },
    },
  });
  await page.getByRole("tab", { name: "Versions" }).click();
  const versions = page.getByRole("region", { name: "Versions of this job" });
  await expect(versions.getByRole("row").filter({ hasText: "Current" })).toContainText("3");
  await expect(versions.getByRole("row").filter({ hasText: "Current" })).toContainText("Asha Rao");

  await open(page, "/w/acme/jobs/gone", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/gone": {
      status: 404,
      json: { error: { code: "not_found", message: "No such job.", support_id: "req_2" } },
    },
  });
  await expect(page.getByRole("heading", { name: "No such job" })).toBeVisible();
});

test("a failed run names its failing task and error first; each attempt links its queries", async ({ page }) => {
  await open(page, "/w/acme/jobs/daily_device_stats");
  await page.getByRole("link", { name: "run_212" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_daily_device_stats\/runs\/run_212$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Run run_212");
  const failure = page.getByRole("region", { name: "What failed" });
  // The last attempt of the failing task, never the task that only failed because of it.
  await expect(failure).toContainText("Task extract, attempt 2");
  await expect(failure).toContainText("DIVIDE_BY_ZERO");
  await expect(failure).not.toContainText("aggregate");
  await expect(failure.getByRole("link", { name: "Query 2" })).toHaveAttribute("href", "/w/acme/queries/q_8a02");
  const grid = page.getByRole("region", { name: "Task attempts" });
  await expect(grid.getByRole("row").filter({ hasText: "aggregate" })).toContainText("Upstream failed");
  await expect(grid.getByRole("row").filter({ hasText: "TABLE_OR_VIEW_NOT_FOUND" })).toContainText("1 min 0 s");
  // An ended run has no Cancel.
  await expect(page.getByRole("button", { name: "Cancel run" })).toHaveCount(0);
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
  await expect(page.getByRole("region", { name: "What failed" })).toHaveCount(0);
  await expect(page.getByText("Took 1 min 0 s")).toBeVisible();
  await page.getByRole("button", { name: "Cancel run" }).click();
  await expect(page.getByRole("status")).toContainText("Cancel asked");
  await expect(page.locator(".k-page-head")).toContainText("Cancelling");
  await expect(page.getByRole("button", { name: "Cancel run" })).toHaveCount(0);
  expect(
    stubs.sent.some(
      (s) => s.method === "POST" && s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs/run_213:cancel",
    ),
  ).toBe(true);
});

test("an unknown run says so and links back to its job", async ({ page }) => {
  await open(page, "/w/acme/jobs/daily_device_stats/runs/run_9", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs/run_9": {
      status: 404,
      json: { error: { code: "not_found", message: "no such run", support_id: "s-1" } },
    },
  });
  await expect(page.getByRole("heading", { name: "No such run" })).toBeVisible();
  await expect(page.getByRole("link", { name: "daily_device_stats" }).last()).toHaveAttribute(
    "href",
    "/w/acme/jobs/daily_device_stats",
  );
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
  await expect(page.getByRole("status")).toHaveText("Run run_213 queued.");
  await expect(form).toHaveCount(0);
  const post = stubs.sent.find((s) => s.method === "POST" && s.path.endsWith(":run"));
  expect(post?.request.postDataJSON()).toEqual({ parameters: { day: "2026-11-27" } });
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
  await page.goto("/w/acme/jobs/job_daily_device_stats/runs/run_213");
  const grid = page.getByRole("region", { name: "Task attempts" });
  await expect(grid.getByRole("row")).toHaveCount(2);
  pages = true;
  overrides[`GET ${at}`] = { json: fullRun(213, "failed") };
  await page.clock.runFor(10_000);
  await expect(page.getByRole("region", { name: "What failed" })).toBeVisible();
  await expect(grid.getByRole("row")).toHaveCount(3);
});
