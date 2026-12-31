// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The job editor against the server's `POST …/jobs` and `PATCH …/jobs/{job}`: the spec's
// test "create a two-task job with a daily schedule; the next-five-times preview matches the time zone", the
// server's problems at their fields, and an edit that sends only what changed with `If-Match`.
import { expect, test, type Page } from "@playwright/test";
import { CAPABILITIES_CREATE_JOB, DAILY, job, JOBS, NOW, stubApi, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs": { json: JOBS },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_CREATE_JOB },
    ...overrides,
  });
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

const CREATED = job("nightly_stats", []);

test("a two-task job with a daily schedule, its next run in its time zone", async ({ page }) => {
  const stubs = await open(page, "/w/acme/jobs", {
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs": { status: 201, json: CREATED },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_nightly_stats": { json: CREATED },
  });
  await page.getByRole("link", { name: "New job" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("New job");

  await page.getByLabel("Name", { exact: true }).fill("nightly_stats");
  await page.getByLabel("Key").first().fill("extract");
  await page.getByLabel("Statement 1").fill("INSERT OVERWRITE stats SELECT * FROM raw");
  await page.getByRole("button", { name: "Add a task" }).click();
  // The new task's key takes focus and it runs after the last one.
  await expect(page.getByLabel("Key").nth(1)).toBeFocused();
  await page.getByLabel("Key").nth(1).fill("aggregate");
  // The form writes SQL and dbt tasks, so a new task has no other type.
  await expect(page.getByLabel("Type").nth(1).getByRole("option")).toHaveText(["SQL", "dbt"]);
  const second = page.getByRole("group", { name: "Task 2: aggregate" });
  await expect(second.getByRole("checkbox", { name: "extract" })).toBeChecked();

  // A task without a statement is stopped here, at the statement.
  await page.getByRole("button", { name: "Create job" }).click();
  await expect(page.getByRole("alert")).toHaveText("1 field needs a change before saving.");
  await expect(second.getByLabel("Statement 1")).toBeFocused();
  await expect(page.getByText("A SQL task has at least one statement.")).toBeVisible();
  await second.getByLabel("Statement 1").fill("SELECT count(*) FROM stats");

  await page.getByRole("button", { name: "Add a schedule" }).click();
  await page.getByLabel("Time zone").selectOption("Asia/Kolkata");
  await expect(page.getByText("Next run:")).toHaveText("Next run: Fri, Nov 27, 02:00 AM (Thu, Nov 26, 08:30 PM UTC)");
  const preview = stubs.sent.findLast((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/fires/preview");
  expect(new URL(preview?.request.url() ?? "http://x").searchParams.get("time_zone")).toBe("Asia/Kolkata");

  await page.getByRole("button", { name: "Create job" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_nightly_stats$/);
  const post = stubs.sent.find((s) => s.method === "POST" && s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs");
  expect(post?.request.postDataJSON()).toEqual({
    name: "nightly_stats",
    definition: {
      tasks: [
        {
          key: "extract",
          kind: "sql",
          statements: ["INSERT OVERWRITE stats SELECT * FROM raw"],
          after: [],
          retries: 0,
          retry_backoff_seconds: 30,
          timeout_seconds: null,
        },
        {
          key: "aggregate",
          kind: "sql",
          statements: ["SELECT count(*) FROM stats"],
          after: ["extract"],
          retries: 0,
          retry_backoff_seconds: 30,
          timeout_seconds: null,
        },
      ],
      triggers: [{ kind: "cron", expression: "0 2 * * *", time_zone: "Asia/Kolkata", overlap: "skip" }],
      parameters: {},
      timeout_seconds: null,
      compute: "auto",
    },
  });
});

test("the server's problems land at their fields, and a schedule's problem shows as it is typed", async ({ page }) => {
  await open(page, "/w/acme/jobs/new", {
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs": {
      status: 400,
      json: {
        error: {
          code: "invalid_request",
          class: "KRISHIV_JOB_DEFINITION_INVALID",
          message: "The job's definition cannot be saved.",
          details: [{ field: "/definition/triggers/0/time_zone", problem: "unknown time zone" }],
          support_id: "stub-400",
        },
      },
    },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/fires/preview": {
      status: 400,
      json: {
        error: {
          code: "invalid_request",
          message: "The schedule cannot be read.",
          details: [{ field: "expression", problem: "field 2 of the cron expression is not valid: out of range" }],
          support_id: "stub-400",
        },
      },
    },
  });
  await page.getByLabel("Name", { exact: true }).fill("bad_zone");
  await page.getByLabel("Statement 1").fill("SELECT 1");
  await page.getByRole("button", { name: "Add a schedule" }).click();
  await page.getByLabel("Repeats").selectOption("Cron");
  await page.getByLabel("Cron", { exact: true }).fill("0 25 * * *");
  await expect(page.getByText("field 2 of the cron expression is not valid: out of range")).toBeVisible();

  await page.getByRole("button", { name: "Create job" }).click();
  await expect(page.getByLabel("Time zone")).toBeFocused();
  await expect(page.getByLabel("Time zone")).toHaveAttribute("aria-invalid", "true");
  await expect(page.getByText("unknown time zone")).toBeVisible();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/new$/);
});

const EDIT: Overrides = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/daily_device_stats": { json: DAILY },
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs": { json: { items: [] } },
};

test("every refusal of a save is read: at the type, the compute and the schedules, and one no field has", async ({
  page,
}) => {
  await open(page, "/w/acme/jobs/daily_device_stats/edit", {
    ...EDIT,
    "PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats": {
      status: 400,
      json: {
        error: {
          code: "invalid_request",
          class: "KRISHIV_JOB_DEFINITION_INVALID",
          message: "The job's definition cannot be saved.",
          details: [
            { field: "/definition/triggers", problem: "a job has at most 10 triggers" },
            { field: "/definition/compute", problem: "no such compute" },
            { field: "/definition/tasks/1/kind", problem: "python tasks are not run yet" },
            { field: "/definition/tasks/1/run_if", problem: "run_if needs after" },
          ],
          support_id: "stub-400",
        },
      },
    },
  });
  await page.getByText("More options").first().click();
  await page.getByLabel("Retries").first().fill("2");
  await page.getByRole("button", { name: "Save a new version" }).click();
  // A task saved as Python keeps its type; the answer's first field takes focus.
  const kind = page.getByLabel("Type").nth(1);
  await expect(kind).toBeFocused();
  await expect(kind).toHaveValue("python");
  await expect(kind).toHaveAccessibleDescription("python tasks are not run yet");
  const compute = page.getByLabel("Compute", { exact: true });
  await expect(compute).toHaveAttribute("aria-invalid", "true");
  await expect(compute).toHaveAccessibleDescription(/^no such compute/);
  await expect(page.getByRole("region", { name: "When it runs" })).toContainText("a job has at most 10 triggers");
  const callout = page.getByRole("alert");
  await expect(callout).toContainText("4 fields need a change before saving.");
  await expect(callout).toContainText("/definition/tasks/1/run_if: run_if needs after");
  await expect(callout).not.toContainText("no such compute");
});

test("Edit sends only the changed definition with If-Match, and a rename alone", async ({ page }) => {
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats", {
    ...EDIT,
    "PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats": {
      json: { ...DAILY, current_version: 4, version: 8 },
    },
  });
  await page.getByRole("button", { name: "More actions: daily_device_stats" }).click();
  await page.getByRole("menuitem", { name: "Edit" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Edit daily_device_stats");
  await expect(page.getByText("Saving makes version 4.")).toBeVisible();
  await expect(page.getByLabel("Statement 2")).toHaveValue("SELECT 2");
  await expect(page.getByLabel("File", { exact: true })).toHaveValue("jobs/aggregate.py");
  const more = page.getByText("More options");
  // What is set reads on the closed part.
  await expect(more.nth(1)).toContainText("Time limit (min): 60");
  await more.nth(1).click();
  await expect(page.getByLabel("Time limit (min)").nth(1)).toHaveValue("60");

  await page.getByText("More options").first().click();
  await page.getByLabel("Retries").first().fill("2");
  await page.getByRole("button", { name: "Save a new version" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_daily_device_stats$/);
  const patch = stubs.sent.find((s) => s.method === "PATCH");
  expect(patch?.request.headers()["if-match"]).toBe('"7"');
  const sent = patch?.request.postDataJSON() as { name?: string; definition: { tasks: { retries: number }[] } };
  expect(sent.name).toBeUndefined();
  expect(sent.definition.tasks.map((t) => t.retries)).toEqual([2, 1]);
});

test("a rename makes no version; a task's new key follows into the after lists", async ({ page }) => {
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats/edit", {
    ...EDIT,
    "PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats": {
      json: { ...DAILY, name: "device_stats" },
    },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats": {
      json: { ...DAILY, name: "device_stats" },
    },
  });
  await page.getByLabel("Name", { exact: true }).fill("device_stats");
  await page.getByRole("button", { name: "Save a new version" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_daily_device_stats$/);
  expect(stubs.sent.find((s) => s.method === "PATCH")?.request.postDataJSON()).toEqual({ name: "device_stats" });

  await page.goto("/w/acme/jobs/daily_device_stats/edit");
  await page.getByLabel("Key").first().fill("load");
  await page.getByLabel("Key").first().blur();
  const second = page.getByRole("group", { name: "Task 2: aggregate" });
  await expect(second.getByRole("checkbox", { name: "load" })).toBeChecked();
  await expect(second.getByRole("checkbox", { name: "extract" })).toHaveCount(0);
});

test("someone saved in between: what was typed stays, and the next save goes on their version", async ({ page }) => {
  const overrides: Overrides = {
    ...EDIT,
    "PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats": {
      status: 412,
      json: { error: { code: "precondition_failed", message: "The job changed.", support_id: "stub-412" } },
    },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats": {
      json: { ...DAILY, current_version: 4, version: 8 },
    },
  };
  // stubApi reads this object on each call, so a later answer is set by changing it.
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto("/w/acme/jobs/daily_device_stats/edit");
  await stubs.settled();
  await page.getByText("More options").first().click();
  await page.getByLabel("Retries").first().fill("3");
  await page.getByRole("button", { name: "Save a new version" }).click();
  await expect(page.getByRole("alert")).toContainText("Someone saved this job while you were editing.");
  await expect(page.getByRole("alert")).toContainText("version 4");
  await expect(page.getByLabel("Retries").first()).toHaveValue("3");

  overrides["PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats"] = {
    json: { ...DAILY, current_version: 5, version: 9 },
  };
  await page.getByRole("button", { name: "Save a new version" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_daily_device_stats$/);
  const patches = stubs.sent.filter((s) => s.method === "PATCH");
  expect(patches.map((s) => s.request.headers()["if-match"])).toEqual(['"7"', '"8"']);
});

test("a job that runs as someone else: Save asks, then sends the change as the caller", async ({ page }) => {
  const overrides: Overrides = {
    ...EDIT,
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/daily_device_stats": {
      json: { ...DAILY, run_as: { kind: "person", id: "usr_priya", name: "Priya Shah" } },
    },
    "PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats": {
      status: 403,
      json: {
        error: {
          code: "KRISHIV_JOB_RUN_AS_NOT_ALLOWED",
          message: "A job may run only as its caller.",
          support_id: "req_3",
        },
      },
    },
  };
  // stubApi reads this object on each call, so a later answer is set by changing it.
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto("/w/acme/jobs/daily_device_stats/edit");
  await page.getByText("More options").first().click();
  await page.getByLabel("Retries").first().fill("2");
  await page.getByRole("button", { name: "Save a new version" }).click();
  const dialog = page.getByRole("dialog", { name: "Run this job as you?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("This job runs as Priya Shah.");

  overrides["PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats"] = {
    json: { ...DAILY, current_version: 4 },
  };
  await dialog.getByRole("button", { name: "Save and run as me" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_daily_device_stats$/);
  const patches = stubs.sent.filter((s) => s.method === "PATCH").map((s) => s.request.postDataJSON() as object);
  expect(patches).toHaveLength(2);
  expect(patches[0]).not.toHaveProperty("run_as");
  expect(patches[1]).toMatchObject({ run_as: "m-1", definition: { tasks: [{ retries: 2 }, { retries: 1 }] } });
});

test("a schedule is picked without cron, and a problem under More options opens it", async ({ page }) => {
  const stubs = await open(page, "/w/acme/jobs/new", {
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs": { status: 201, json: CREATED },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_nightly_stats": { json: CREATED },
  });
  await page.getByLabel("Name", { exact: true }).fill("nightly_stats");
  await page.getByLabel("Statement 1").fill("SELECT 1");
  await page.getByRole("button", { name: "Add a schedule" }).click();
  await page.getByLabel("Repeats").selectOption("Every week");
  await page.getByLabel("Day of the week").selectOption("Friday");
  await page.getByLabel("Time", { exact: true }).fill("06:45");
  await expect(page.getByLabel("Cron", { exact: true })).toHaveCount(0);

  const more = page.getByText("More options").first();
  await more.click();
  await page.getByLabel("Retries").fill("many");
  await more.click();
  await expect(page.getByLabel("Retries")).toBeHidden();
  await page.getByRole("button", { name: "Create job" }).click();
  await expect(page.getByLabel("Retries")).toBeFocused();
  await page.getByLabel("Retries").fill("1");

  await page.getByRole("button", { name: "Create job" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_nightly_stats$/);
  const post = stubs.sent.find((s) => s.method === "POST" && s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs");
  const sent = post?.request.postDataJSON() as { definition: { compute: string; triggers: { expression: string }[] } };
  expect(sent.definition.compute).toBe("auto");
  expect(sent.definition.triggers.map((t) => t.expression)).toEqual(["45 6 * * 5"]);
});

test("an ingest task is shown as kept, in the form and in the job's tasks, and fits every screen", async ({ page }) => {
  test.setTimeout(120_000);
  const load = job("load_shop", ["succeeded"], {
    definition: {
      tasks: [
        {
          key: "load_shop",
          kind: "ingest",
          ingest: {
            source: { connection: "shop_db" },
            into: "main.shop",
            streams: [{ table: "public.orders", mode: "full" }],
          },
        },
        { key: "report", kind: "sql", statements: ["SELECT 1"], after: ["load_shop"] },
      ],
      triggers: [],
    },
  });
  const jobs = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs";
  const stubs = await open(page, "/w/acme/jobs/load_shop/edit", {
    [`GET ${jobs}/load_shop`]: { json: load },
    [`GET ${jobs}/job_load_shop`]: { json: load },
    [`GET ${jobs}/job_load_shop/backfills`]: { json: { items: [] } },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs": { json: { runs: [] } },
  });
  await expect(page.getByText("This task's source and tables are kept as saved.")).toBeVisible();
  // After a switch away, the saved type is still offered.
  const kind = page.locator('select[id$="-t0-kind"]');
  await kind.selectOption("sql");
  await kind.selectOption("ingest");
  await expect(page.getByText("This task's source and tables are kept as saved.")).toBeVisible();
  await fitsEverywhere(page, page.getByRole("main"));

  await page.goto("/w/acme/jobs/job_load_shop");
  await stubs.settled();
  await page.getByRole("link", { name: "Tasks" }).last().click();
  await expect(page.getByRole("main").getByText("Ingest").first()).toBeVisible();
  await fitsEverywhere(page, page.getByRole("main"));
});
