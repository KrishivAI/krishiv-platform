// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The job editor against the server's `POST …/jobs` and `PATCH …/jobs/{job}`: the spec's
// test "create a two-task job with a daily schedule; the next-five-times preview matches the time zone", the
// server's problems at their fields, and an edit that sends only what changed with `If-Match`.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import {
  CAPABILITIES_CREATE_JOB,
  COMPUTES,
  DAILY,
  job,
  followLink,
  JOBS,
  ME,
  NOW,
  stubApi,
  WORKSPACES,
  type Overrides,
} from "./stubs";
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

/** A step in the picture of the steps, and the section with its fields. */
const card = (page: Page, key: string) => page.locator(".fl-card").filter({ hasText: key });
const fields = (page: Page, name: string) => page.getByRole("complementary", { name, exact: true });
const save = (page: Page) => page.getByRole("button", { name: "Save", exact: true });
/** The tries of a step as a number of its own. */
async function tries(page: Page, retries: string) {
  await page.getByLabel("If it fails").selectOption("Other…");
  await page.getByLabel("Retries").fill(retries);
}

const CREATED = job("nightly_stats", []);

test("a two-task job with a daily schedule, its next run in its time zone", async ({ page }) => {
  const stubs = await open(page, "/w/acme/jobs", {
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs": { status: 201, json: CREATED },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_nightly_stats": { json: CREATED },
  });
  await page.getByRole("link", { name: "New", exact: true }).click();
  await page.getByRole("dialog", { name: "New job" }).getByRole("link", { name: "Several steps" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/new$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("New job");
  await fields(page, "Settings").getByLabel("Name", { exact: true }).fill("nightly_stats");
  // It runs every day at 02:00 from the start. The next run follows the chosen time zone.
  await expect(page.getByText("Next run:")).toHaveText("Next run: Sun, Nov 29, 02:00");
  await page.getByLabel("Time zone").selectOption("Asia/Kolkata");
  await expect(page.getByText("Next run:")).toHaveText("Next run: Sun, Nov 29, 02:00 (Sat, Nov 28, 20:30 UTC)");

  // The new step's name takes focus, and it runs after the last one.
  await page.getByRole("button", { name: "Add a step" }).click();
  await expect(fields(page, "task_1").getByLabel("Name", { exact: true })).toBeFocused();
  await page.getByLabel("Name", { exact: true }).fill("extract");
  await page.getByLabel("Statement 1").fill("INSERT OVERWRITE stats SELECT * FROM raw");
  await page.getByRole("button", { name: "Add a step" }).click();
  const second = fields(page, "aggregate");
  await expect(fields(page, "task_2").getByLabel("Name", { exact: true })).toBeFocused();
  await page.getByLabel("Name", { exact: true }).fill("aggregate");
  await expect(second.getByRole("checkbox", { name: "extract" })).toBeChecked();
  // The server runs only SQL steps in a new job, so no type is asked for.
  await expect(page.getByLabel("Type")).toHaveCount(0);

  // A step without a statement is stopped here, at the statement, also from another part.
  await page.getByRole("main").getByRole("button", { name: "Settings", exact: true }).click();
  await expect(fields(page, "Settings")).toBeVisible();
  await save(page).click();
  await expect(page.getByRole("alert")).toHaveText("1 field needs a change before saving.");
  await expect(second.getByLabel("Statement 1")).toBeFocused();
  await expect(page.getByText("A SQL step has at least one statement.")).toBeVisible();
  await expect(card(page, "aggregate")).toContainText("Needs a change");
  await second.getByLabel("Statement 1").fill("SELECT count(*) FROM stats");
  await expect(card(page, "aggregate")).toContainText("SQL");

  const preview = stubs.sent.findLast((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/fires/preview");
  expect(new URL(preview?.request.url() ?? "http://x").searchParams.get("time_zone")).toBe("Asia/Kolkata");

  await save(page).click();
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
  await page.getByRole("button", { name: "Add a step" }).click();
  await page.getByLabel("Statement 1").fill("SELECT 1");
  await page.getByRole("main").getByRole("button", { name: "Settings", exact: true }).click();
  await page.getByLabel("Repeats").selectOption("Cron");
  await page.getByLabel("Cron", { exact: true }).fill("0 25 * * *");
  await expect(page.getByText("field 2 of the cron expression is not valid: out of range")).toBeVisible();

  await save(page).click();
  await expect(page.getByLabel("Time zone")).toBeFocused();
  await expect(page.getByLabel("Time zone")).toHaveAttribute("aria-invalid", "true");
  await expect(page.getByText("unknown time zone")).toBeVisible();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/new$/);
});

const EDIT: Overrides = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/daily_device_stats": { json: DAILY },
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs": { json: { items: [] } },
};

const JOB_PATH = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs";

test("a job that a file starts: its trigger shows as saved and is sent back unchanged", async ({ page }) => {
  const event = { kind: "file_arrived", path: "/Volumes/main/sales/in", glob: "*.csv", min_interval_seconds: 60 };
  const saved = { ...DAILY, definition: { ...DAILY.definition, triggers: [event] } };
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats/edit", {
    ...EDIT,
    [`GET ${JOB_PATH}/daily_device_stats`]: { json: saved },
    [`PATCH ${JOB_PATH}/job_daily_device_stats`]: { json: { ...saved, version: 8 } },
  });
  const settings = fields(page, "Settings");
  await expect(settings).toContainText("When a file arrives in /Volumes/main/sales/in, matching *.csv");
  await expect(settings).toContainText("This is kept as saved; it cannot be changed here.");
  await expect(settings.getByLabel("Repeats")).toHaveCount(0);
  await expect(page.getByRole("main").getByRole("listitem").filter({ hasText: "Settings" })).toContainText(
    "On an event",
  );
  await card(page, "extract").click();
  await tries(page, "2");
  await save(page).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_daily_device_stats$/);
  const sent = stubs.sent.find((s) => s.method === "PATCH")?.request.postDataJSON() as {
    definition: { triggers: unknown };
  };
  expect(sent.definition.triggers).toEqual([event]);
});

test("of two file triggers the one to remove can be told from the other", async ({ page }) => {
  const at = (seconds: number) => ({
    kind: "file_arrived",
    path: "/Volumes/main/sales/in",
    min_interval_seconds: seconds,
  });
  const [often, seldom] = [at(60), at(3600)];
  const saved = { ...DAILY, definition: { ...DAILY.definition, triggers: [often, seldom] } };
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats/edit", {
    ...EDIT,
    [`GET ${JOB_PATH}/daily_device_stats`]: { json: saved },
    [`PATCH ${JOB_PATH}/job_daily_device_stats`]: { json: { ...saved, version: 8 } },
  });
  const one = fields(page, "Settings")
    .getByRole("group", { name: /^Schedule/ })
    .filter({ hasText: "at most once every 1 minute" });
  await one.getByRole("button", { name: /^Remove/ }).click();
  await save(page).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_daily_device_stats$/);
  const sent = stubs.sent.find((s) => s.method === "PATCH")?.request.postDataJSON() as {
    definition: { triggers: unknown };
  };
  expect(sent.definition.triggers).toEqual([seldom]);
});

test("a job that may no longer be read leaves nothing in the form, and what was typed is there when it can be again", async ({
  page,
}) => {
  await open(page, "/w/acme/jobs/daily_device_stats/edit", {
    ...EDIT,
    [`GET ${JOB_PATH}/daily_device_stats`]: [
      { json: DAILY },
      { status: 404, json: { error: { code: "not_found", message: "Not found." } } },
      { status: 503, json: { error: { code: "unavailable", message: "Try again." } } },
      { json: DAILY },
    ],
  });
  const name = fields(page, "Settings").getByLabel("Name", { exact: true });
  await name.fill("typed_name");
  let later = Date.parse(NOW);
  const readAgain = async () => {
    await page.clock.setFixedTime(new Date((later += 600_000)));
    await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  };
  await readAgain();
  await expect(page.getByRole("heading", { level: 1, name: "No such job" })).toBeVisible();
  await expect(name).toHaveCount(0);
  await readAgain();
  await expect(page.getByRole("main").getByText("Try again.")).toBeVisible();
  await expect(name).toHaveCount(0);
  await readAgain();
  await expect(name).toHaveValue("typed_name");
});

test("a list refused beside the form takes the form away until the job can be read again", async ({ page }) => {
  const overrides: Overrides = { ...EDIT };
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto("/w/acme/jobs/daily_device_stats/edit");
  const name = fields(page, "Settings").getByLabel("Name", { exact: true });
  await name.fill("typed_name");
  await expect(page.locator(".jb-side")).toBeVisible();
  await stubs.settled();
  const down = { status: 503, json: { error: { code: "unavailable", message: "Try again." } } };
  const read = `GET ${JOB_PATH}/daily_device_stats`;
  const before = overrides[read];
  overrides[read] = down;
  overrides[`GET ${JOB_PATH}`] = { status: 403, json: { error: { code: "forbidden", message: "You may not." } } };
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 600_000));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await expect(page.getByRole("main").getByText("Try again.")).toBeVisible();
  await expect(name).toHaveCount(0);
  await expect(page.getByRole("main").getByText("extract")).toHaveCount(0);
  if (before) overrides[read] = before;
  else Reflect.deleteProperty(overrides, read);
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 1_200_000));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await expect(name).toHaveValue("typed_name");
});

const GONE = { status: 404, json: { error: { code: "not_found", message: "Not found." } } };
for (const [by, job] of [
  ["name", "daily_device_stats"],
  ["id", DAILY.id],
] as const)
  for (const late of ["save", "list"] as const) {
    test(`a job that may no longer be read before the ${late} is answered shows nothing of it, opened by ${by}`, async ({
      page,
    }) => {
      await open(page, `/w/acme/jobs/${job}/edit`, {
        ...EDIT,
        [`GET ${JOB_PATH}/${DAILY.id}`]: GONE,
        [`GET ${JOB_PATH}/${job}`]: [{ json: DAILY }, GONE],
      });
      let answer = () => {};
      const held = new Promise<void>((done) => (answer = done));
      let saving = false;
      await page.route(`**${JOB_PATH}/${DAILY.id}`, async (route) => {
        if (route.request().method() !== "PATCH") return route.fallback();
        saving = true;
        if (late === "save") await held;
        await route.fulfill({ json: { ...DAILY, name: "newer_name", version: 8 } });
      });
      let listed = false;
      await page.route(
        (url) => url.pathname === JOB_PATH,
        async (route) => {
          // The list read again after the save.
          if (saving && late === "list") {
            listed = true;
            await held;
          }
          return route.fallback();
        },
      );
      await fields(page, "Settings").getByLabel("Name", { exact: true }).fill("newer_name");
      await save(page).click();
      await expect.poll(() => (late === "save" ? saving : listed)).toBe(true);
      await page.clock.setFixedTime(new Date(Date.parse(NOW) + 600_000));
      await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
      const gone = page.getByRole("heading", { level: 1, name: "No such job" });
      await expect(gone).toBeVisible();
      answer();
      // Moving on takes a moment: none comes.
      const moved = page.waitForURL((url) => !url.pathname.endsWith("/edit"), { timeout: 3_000 });
      expect(await moved.then(() => true).catch(() => false)).toBe(false);
      await expect(gone).toBeVisible();
      await expect(page.getByText("newer_name")).toHaveCount(0);
    });
  }

test("a job renamed on its page by name: the old name is read again and shows nothing of it", async ({ page }) => {
  const renamed = { ...DAILY, name: "newer_name", version: 8 };
  await open(page, "/w/acme/jobs/daily_device_stats/edit", {
    ...EDIT,
    [`GET ${JOB_PATH}/${DAILY.id}`]: { json: renamed },
    [`PATCH ${JOB_PATH}/${DAILY.id}`]: { json: renamed },
  });
  await fields(page, "Settings").getByLabel("Name", { exact: true }).fill("newer_name");
  let answer = () => {};
  const held = new Promise<void>((done) => (answer = done));
  let asked = 0;
  await page.route(`**${JOB_PATH}/daily_device_stats`, async (route) => {
    asked++;
    await held;
    await route.fulfill({ json: { ...DAILY, id: "job_replacement", description: "The new one", version: 1 } });
  });
  await save(page).click();
  await expect(page).toHaveURL(/\/jobs\/job_daily_device_stats$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("newer_name");
  await page.goBack();
  await expect(page).toHaveURL(/\/jobs\/daily_device_stats\/edit$/);
  await expect.poll(() => asked).toBe(1);
  // Until that read is answered there is no form to change the renamed job with.
  await expect(save(page)).toHaveCount(0);
  answer();
  await expect(save(page)).toBeVisible();
  await expect(fields(page, "Settings").getByLabel("Name", { exact: true })).toHaveValue("daily_device_stats");
});

test("a job whose reading again after the save fails: its page shows that, and nothing from before the save", async ({
  page,
}) => {
  const DOWN = { status: 503, json: { error: { code: "unavailable", message: "Try again." } } };
  const renamed = { ...DAILY, name: "newer_name", version: 8 };
  await open(page, `/w/acme/jobs/${DAILY.id}/edit`, {
    ...EDIT,
    [`GET ${JOB_PATH}/${DAILY.id}`]: [{ json: DAILY }, { json: renamed }],
    [`PATCH ${JOB_PATH}/${DAILY.id}`]: { json: renamed },
  });
  let down = true;
  await page.route(`**${JOB_PATH}/${DAILY.id}`, (route) =>
    down && route.request().method() === "GET" ? route.fulfill(DOWN) : route.fallback(),
  );
  await fields(page, "Settings").getByLabel("Name", { exact: true }).fill("newer_name");
  await save(page).click();
  await expect(page).toHaveURL(/\/jobs\/job_daily_device_stats$/);
  const main = page.getByRole("main");
  await expect(main.getByText("Try again.")).toBeVisible();
  await expect(main.getByRole("button", { name: "Run now" })).toHaveCount(0);
  await expect(main.getByText("daily_device_stats", { exact: true })).toHaveCount(0);
  down = false;
  await main.getByRole("button", { name: "Try again" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("newer_name");
});

test("a job opened by its name and renamed: that name is read again, and another job has it by now", async ({
  page,
}) => {
  const renamed = { ...DAILY, name: "newer_name", version: 8 };
  const other = { ...DAILY, id: "job_replacement", description: "The new one", paused: true, version: 1 };
  await open(page, "/w/acme/jobs/daily_device_stats", {
    ...EDIT,
    [`GET ${JOB_PATH}/daily_device_stats`]: [{ json: DAILY }, { json: other }],
    [`GET ${JOB_PATH}/${DAILY.id}`]: [{ json: DAILY }, { json: renamed }],
    [`PATCH ${JOB_PATH}/${DAILY.id}`]: { json: renamed },
  });
  await page.getByRole("link", { name: "Change", exact: true }).click();
  await fields(page, "Settings").getByLabel("Name", { exact: true }).fill("newer_name");
  await save(page).click();
  await expect(page).toHaveURL(/\/jobs\/job_daily_device_stats$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("newer_name");
  await page.goBack();
  await page.goBack();
  await expect(page).toHaveURL(/\/jobs\/daily_device_stats$/);
  await expect(page.getByRole("link", { name: "Change", exact: true })).toHaveAttribute(
    "href",
    "/w/acme/jobs/job_replacement/edit",
  );
});

test("Pause answered late, and the job cannot be read then: its editor keeps what is typed, and leaving asks", async ({
  page,
}) => {
  await open(page, "/w/acme/jobs/daily_device_stats", EDIT);
  let down = false;
  let refused = 0;
  await page.route(`**${JOB_PATH}/${DAILY.id}`, (route) => {
    if (!down || route.request().method() !== "GET") return route.fallback();
    refused += 1;
    return route.fulfill({ status: 503, json: { error: { code: "unavailable", message: "Try again." } } });
  });
  const waiting = Promise.withResolvers<void>();
  await page.route(`**${JOB_PATH}/${DAILY.id}:pause`, async (route) => {
    await waiting.promise;
    await route.fulfill({ json: { ...DAILY, paused: true } });
  });
  await page.getByRole("button", { name: "More actions" }).click();
  await page.getByRole("menuitem", { name: "Pause" }).click();
  await page.getByRole("link", { name: "Change", exact: true }).click();
  const typed = fields(page, "Settings").getByLabel("Name", { exact: true });
  await typed.fill("typed_meanwhile");
  down = true;
  waiting.resolve();
  await expect.poll(() => refused).toBeGreaterThan(0);
  await expect(typed).toHaveValue("typed_meanwhile");
  await page.goBack();
  await expect(page.getByRole("dialog", { name: "Leave without saving?" })).toBeVisible();
  await expect(page).toHaveURL(/\/edit$/);
});

test("a job that is gone while its form has changes: leaving still asks", async ({ page }) => {
  await open(page, `/w/acme/jobs/${DAILY.id}/edit`, {
    ...EDIT,
    [`GET ${JOB_PATH}/${DAILY.id}`]: [{ json: DAILY }, GONE],
  });
  await fields(page, "Settings").getByLabel("Name", { exact: true }).fill("typed_meanwhile");
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 600_000));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  const gone = page.getByRole("heading", { level: 1, name: "No such job" });
  await expect(gone).toBeVisible();
  const ask = page.getByRole("dialog", { name: "Leave without saving?" });
  await page.getByRole("link", { name: "Activity" }).click();
  await expect(ask).toBeVisible();
  await ask.getByRole("button", { name: "Leave" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/activity$/);
});

test("another job that has the name by now is changed from its own definition, not from the one that is gone", async ({
  page,
}) => {
  const other = { ...DAILY, id: "job_replacement", description: "The new one", version: 1, current_version: 1 };
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats/edit", {
    ...EDIT,
    [`GET ${JOB_PATH}/daily_device_stats`]: [
      { json: DAILY },
      { status: 404, json: { error: { code: "not_found", message: "Not found." } } },
      { json: other },
    ],
    [`PATCH ${JOB_PATH}/job_replacement`]: { json: { ...other, name: "newer_name", version: 2 } },
  });
  const name = fields(page, "Settings").getByLabel("Name", { exact: true });
  await expect(name).toHaveValue("daily_device_stats");
  let later = Date.parse(NOW);
  const readAgain = async () => {
    await page.clock.setFixedTime(new Date((later += 600_000)));
    await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  };
  await readAgain();
  await expect(page.getByRole("heading", { level: 1, name: "No such job" })).toBeVisible();
  await readAgain();
  await expect(name).toHaveValue("daily_device_stats");
  await name.fill("newer_name");
  await save(page).click();
  await expect
    .poll(() => stubs.sent.filter((s) => s.method === "PATCH").map((s) => [s.path, s.request.postDataJSON()]))
    .toEqual([[`${JOB_PATH}/job_replacement`, { name: "newer_name" }]]);
});

test("another job has the name while the form has changes: they stay, and are saved to their own job", async ({
  page,
}) => {
  const other = { ...DAILY, id: "job_replacement", description: "The new one", version: 1, current_version: 1 };
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats/edit", {
    ...EDIT,
    [`GET ${JOB_PATH}/daily_device_stats`]: [{ json: DAILY }, { json: other }],
    [`PATCH ${JOB_PATH}/${DAILY.id}`]: { json: { ...DAILY, name: "typed_name", version: 8 } },
  });
  const name = fields(page, "Settings").getByLabel("Name", { exact: true });
  await name.fill("typed_name");
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 600_000));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await expect(page).toHaveURL(/\/jobs\/job_daily_device_stats\/edit$/);
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expect(name).toHaveValue("typed_name");
  // Leaving still asks, and Stay keeps it.
  const ask = page.getByRole("dialog", { name: "Leave without saving?" });
  await page.getByRole("link", { name: "Activity" }).click();
  await ask.getByRole("button", { name: "Stay" }).click();
  await save(page).click();
  await expect
    .poll(() => stubs.sent.filter((s) => s.method === "PATCH").map((s) => [s.path, s.request.postDataJSON()]))
    .toEqual([[`${JOB_PATH}/${DAILY.id}`, { name: "typed_name" }]]);
});

test("a container step is shown as kept", async ({ page }) => {
  const tasks = [
    { key: "export", kind: "container", image: "registry.example/tool@sha256:00", command: ["tool"] },
    { key: "report", kind: "sql", statements: ["SELECT 1"], after: ["export"] },
  ];
  await open(page, "/w/acme/jobs/daily_device_stats/edit", {
    ...EDIT,
    [`GET ${JOB_PATH}/daily_device_stats`]: { json: { ...DAILY, definition: { ...DAILY.definition, tasks } } },
  });
  await expect(card(page, "export")).toContainText("Container");
  await card(page, "export").click();
  await expect(page.getByText("This step's image and command are kept as saved.")).toBeVisible();
});

test("a step that runs nothing itself has no tries and no time limit", async ({ page }) => {
  const tasks = [
    { key: "extract", kind: "sql", statements: ["SELECT 1"] },
    { key: "enough", kind: "condition", expression: "1 > 0", after: ["extract"] },
    { key: "regions", kind: "for_each", items: ["eu"], task: { kind: "sql", statements: ["SELECT 1"] } },
  ];
  await open(page, "/w/acme/jobs/daily_device_stats/edit", {
    ...EDIT,
    [`GET ${JOB_PATH}/daily_device_stats`]: { json: { ...DAILY, definition: { ...DAILY.definition, tasks } } },
  });
  for (const [key, count] of [
    ["extract", 1],
    ["enough", 0],
    ["regions", 0],
  ] as const) {
    await card(page, key).click();
    await expect(fields(page, key).getByLabel("Name", { exact: true })).toBeVisible();
    await expect(fields(page, key).getByLabel("If it fails")).toHaveCount(count);
    await expect(fields(page, key).getByLabel("Stop it after")).toHaveCount(count);
  }
});

test("a refresh that fails keeps the form and what is typed in it", async ({ page }) => {
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats/edit", {
    ...EDIT,
    [`GET ${JOB_PATH}/daily_device_stats`]: [
      { json: DAILY },
      { status: 503, json: { error: { code: "unavailable", message: "Try again." } } },
    ],
  });
  const name = page.getByLabel("Name", { exact: true });
  await name.fill("typed_name");
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 600_000));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  const reads = () => stubs.sent.filter((s) => s.method === "GET" && s.path === `${JOB_PATH}/daily_device_stats`);
  await expect.poll(() => reads().length).toBeGreaterThan(1);
  await stubs.settled();
  await expect(name).toHaveValue("typed_name");
});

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
  await card(page, "extract").click();
  await tries(page, "2");
  await save(page).click();
  // A step saved as Python keeps its type; the answer's first field takes focus, in the part that has it.
  const kind = fields(page, "aggregate").getByLabel("Type");
  await expect(kind).toBeFocused();
  await expect(kind).toHaveValue("python");
  await expect(kind).toHaveAccessibleDescription("python tasks are not run yet");
  const callout = page.getByRole("alert");
  await expect(callout).toContainText("4 fields need a change before saving.");
  await expect(callout).toContainText("/definition/tasks/1/run_if: run_if needs after");
  await expect(callout).not.toContainText("no such compute");
  // The settings have the other two, and their row says so.
  const row = page.getByRole("main").getByRole("listitem").filter({ hasText: "Settings" });
  await expect(row).toContainText("Needs a change");
  await row.getByRole("button").click();
  const compute = page.getByLabel("Runs on", { exact: true });
  await expect(compute).toHaveAttribute("aria-invalid", "true");
  await expect(compute).toHaveAccessibleDescription(/^no such compute/);
  await expect(fields(page, "Settings")).toContainText("a job has at most 10 triggers");
});

test("Edit sends only the changed definition with If-Match, and a rename alone", async ({ page }) => {
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats", {
    ...EDIT,
    "PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats": {
      json: { ...DAILY, current_version: 4, version: 8 },
    },
  });
  await page.getByRole("link", { name: "Change", exact: true }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("daily_device_stats");
  await expect(page.getByText("Saving makes version 4.")).toBeVisible();
  await card(page, "aggregate").click();
  await expect(page.getByLabel("File", { exact: true })).toHaveValue("jobs/aggregate.py");
  await expect(page.getByLabel("Stop it after")).toHaveValue("60");
  // Its own number of tries is none of the usual answers, so its fields show.
  await expect(page.getByLabel("Retries")).toHaveValue("1");
  await card(page, "extract").click();
  await expect(card(page, "extract")).toHaveAttribute("aria-pressed", "true");
  await expect(page.getByLabel("Statement 2")).toHaveValue("SELECT 2");
  await tries(page, "2");
  await expect(page.getByText("Your change is not saved yet")).toBeVisible();
  await save(page).click();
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
  await save(page).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_daily_device_stats$/);
  expect(stubs.sent.find((s) => s.method === "PATCH")?.request.postDataJSON()).toEqual({ name: "device_stats" });

  await page.goto("/w/acme/jobs/daily_device_stats/edit");
  await card(page, "extract").click();
  await fields(page, "extract").getByLabel("Name", { exact: true }).fill("load");
  await page.getByLabel("Name", { exact: true }).blur();
  await card(page, "aggregate").click();
  await expect(page.getByRole("checkbox", { name: "load" })).toBeChecked();
  await expect(page.getByRole("checkbox", { name: "extract" })).toHaveCount(0);
});

test("someone saved in between: what was typed stays, and the next save goes on their version", async ({ page }) => {
  const overrides: Overrides = {
    ...EDIT,
    "PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats": {
      status: 412,
      json: { error: { code: "precondition_failed", message: "The job changed.", support_id: "stub-412" } },
    },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats": {
      json: {
        ...DAILY,
        current_version: 4,
        version: 8,
        definition: {
          ...DAILY.definition,
          pause_after_failures: 5,
          tasks: [{ key: "first", kind: "condition", expression: "1 = 1" }, ...DAILY.definition.tasks],
        },
      },
    },
  };
  // stubApi reads this object on each call, so a later answer is set by changing it.
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto("/w/acme/jobs/daily_device_stats/edit");
  await stubs.settled();
  await card(page, "extract").click();
  await tries(page, "3");
  await save(page).click();
  await expect(page.getByRole("alert")).toContainText("Someone saved this job while you were editing.");
  await expect(page.getByRole("alert")).toContainText("version 4");
  await expect(page.getByLabel("Retries")).toHaveValue("3");
  // The step they put before it is there, and the chosen one is still the one that was open.
  await expect(card(page, "first")).toBeVisible();
  await expect(fields(page, "extract").getByLabel("Name", { exact: true })).toHaveValue("extract");

  overrides["PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats"] = {
    json: { ...DAILY, current_version: 5, version: 9 },
  };
  await save(page).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_daily_device_stats$/);
  const patches = stubs.sent.filter((s) => s.method === "PATCH");
  expect(patches.map((s) => s.request.headers()["if-match"])).toEqual(['"7"', '"8"']);
  // What they changed is not taken back.
  expect(patches[1]?.request.postDataJSON()).toMatchObject({ definition: { pause_after_failures: 5 } });
  expect(patches[1]?.request.postDataJSON().definition.tasks[0]).toMatchObject({ key: "first", kind: "condition" });
});

test("someone renamed the step that was changed here: it is asked, and nothing is saved before the answer", async ({
  page,
}) => {
  const overrides: Overrides = {
    ...EDIT,
    "PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats": {
      status: 412,
      json: { error: { code: "precondition_failed", message: "The job changed.", support_id: "stub-412" } },
    },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats": {
      json: {
        ...DAILY,
        current_version: 4,
        version: 8,
        definition: {
          ...DAILY.definition,
          tasks: DAILY.definition.tasks.map((t) => ({
            ...t,
            ...(t.key === "extract" ? { key: "load", retries: 7 } : {}),
            after: ((t as { after?: string[] }).after ?? []).map((up) => (up === "extract" ? "load" : up)),
          })),
        },
      },
    },
  };
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto("/w/acme/jobs/daily_device_stats/edit");
  await stubs.settled();
  await card(page, "extract").click();
  await tries(page, "3");
  await save(page).click();
  const question = page.getByRole("alert");
  await expect(question).toContainText("These differ: step extract.");
  await expect(page.getByLabel("Retries")).toHaveValue("3");
  await expect(card(page, "load")).toHaveCount(0);
  await fitsEverywhere(page, question);
  // Saving again sends the version the form was opened on, so the server refuses it, and the question stays.
  await save(page).click();
  const patches = () => stubs.sent.filter((s) => s.method === "PATCH").map((s) => s.request.headers()["if-match"]);
  await expect.poll(patches).toEqual(['"7"', '"7"']);
  const other = question.getByRole("button", { name: "Drop mine, load the saved job" });
  await other.focus();
  await page.keyboard.press("Enter");
  await expect(question).toHaveCount(0);
  await expect(page.locator("#main")).toBeFocused();
  await expect(card(page, "extract")).toHaveCount(0);
  await card(page, "load").click();
  await expect(page.getByLabel("Retries")).toHaveValue("7");

  overrides["PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats"] = {
    json: { ...DAILY, current_version: 5, version: 9 },
  };
  await tries(page, "2");
  await save(page).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_daily_device_stats$/);
  expect(patches()).toEqual(['"7"', '"7"', '"8"']);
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
  await card(page, "extract").click();
  await tries(page, "2");
  await save(page).click();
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

test("Save and run as me sends nothing once another person is signed in", async ({ page }) => {
  const at = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs";
  const overrides: Overrides = {
    ...EDIT,
    [`GET ${at}/daily_device_stats`]: {
      json: { ...DAILY, run_as: { kind: "person", id: "usr_priya", name: "Priya Shah" } },
    },
    [`PATCH ${at}/job_daily_device_stats`]: { status: 403, json: ERROR("KRISHIV_JOB_RUN_AS_NOT_ALLOWED") },
  };
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats/edit", overrides);
  await card(page, "extract").click();
  await tries(page, "2");
  await save(page).click();
  const mine = page.getByRole("dialog", { name: "Run this job as you?" }).getByRole("button", {
    name: "Save and run as me",
  });
  await expect(mine).toBeVisible();
  const asked = await other(page);
  await mine.click();
  await expect.poll(asked).toBeGreaterThan(0);
  await page.waitForTimeout(500);
  expect(stubs.sent.filter((s) => s.method === "PATCH")).toHaveLength(1);
});

test("a schedule is picked without cron, and a problem in a closed part opens it", async ({ page }) => {
  const stubs = await open(page, "/w/acme/jobs/new", {
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs": { status: 201, json: CREATED },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_nightly_stats": { json: CREATED },
  });
  await page.getByLabel("Name", { exact: true }).fill("nightly_stats");
  await page.getByRole("button", { name: "Add a step" }).click();
  await page.getByLabel("Statement 1").fill("SELECT 1");
  await page.getByRole("main").getByRole("button", { name: "Settings", exact: true }).click();
  await page.getByLabel("Repeats").selectOption("Every week");
  await page.getByLabel("Day of the week").selectOption("Friday");
  await page.getByLabel("At", { exact: true }).fill("06:45");
  await expect(page.getByLabel("Cron", { exact: true })).toHaveCount(0);

  // A mistake under More options of the settings, then another step's fields on screen.
  const limit = page.getByLabel("Time limit of a run (min)");
  await page.getByText("More options").click();
  await limit.fill("many");
  await card(page, "task_1").click();
  await expect(limit).toHaveCount(0);
  await save(page).click();
  await expect(limit).toBeFocused();
  await limit.fill("90");

  await save(page).click();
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
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs": { json: { items: [] } },
  });
  await card(page, "load_shop").click();
  await expect(page.getByText("This step's source and tables are kept as saved.")).toBeVisible();
  // After a switch away, the saved type is still offered.
  const kind = page.getByLabel("Type");
  await kind.selectOption("sql");
  await kind.selectOption("ingest");
  await expect(page.getByText("This step's source and tables are kept as saved.")).toBeVisible();
  await fitsEverywhere(page, page.getByRole("main"));

  await page.goto("/w/acme/jobs/job_load_shop");
  await stubs.settled();
  await page.getByRole("link", { name: "Steps in detail" }).last().click();
  await expect(page.getByRole("main").getByText("Ingest").first()).toBeVisible();
  await fitsEverywhere(page, page.getByRole("main"));
});

const POST = "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs";

test("New asks what to run; a query is saved as a job of one step", async ({ page }) => {
  const stubs = await open(page, "/w/acme/jobs", {
    [POST]: { status: 201, json: CREATED },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_nightly_stats": { json: CREATED },
  });
  // By keyboard alone, and Escape and Back lead one window back.
  await page.getByRole("link", { name: "New", exact: true }).focus();
  await page.keyboard.press("Enter");
  const dialog = page.getByRole("dialog", { name: "New job" });
  await expect(dialog).toContainText("What should run?");
  await dialog.getByRole("button", { name: "A query" }).focus();
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/\?new=query$/);
  await expect(dialog.getByLabel("Query")).toBeFocused();
  await dialog.getByRole("button", { name: "Back" }).click();
  await expect(page).toHaveURL(/\?new=job$/);
  await dialog.getByRole("button", { name: "A query" }).click();
  await fitsEverywhere(page, dialog, { modal: true });

  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(dialog.getByLabel("Query")).toHaveAccessibleDescription(/^Type the query to run\./);
  await expect(dialog.getByLabel("Name", { exact: true })).toHaveAttribute("aria-invalid", "true");
  expect(stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith("/jobs"))).toHaveLength(0);

  await dialog.getByLabel("Query").fill("INSERT OVERWRITE stats SELECT * FROM raw");
  await dialog.getByLabel("Name", { exact: true }).fill("nightly_stats");
  await dialog.getByLabel("At", { exact: true }).fill("07:00");
  await dialog.getByLabel("Time zone").selectOption("Asia/Kolkata");
  await dialog.getByLabel("If it fails").selectOption("Try once more, after 1 minute");
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_nightly_stats$/);
  const post = stubs.sent.find((s) => s.method === "POST" && s.path.endsWith("/jobs"));
  expect(post?.request.postDataJSON()).toEqual({
    name: "nightly_stats",
    definition: {
      tasks: [
        {
          key: "main",
          kind: "sql",
          statements: ["INSERT OVERWRITE stats SELECT * FROM raw"],
          after: [],
          retries: 1,
          retry_backoff_seconds: 60,
          timeout_seconds: null,
        },
      ],
      triggers: [{ kind: "cron", expression: "0 7 * * *", time_zone: "Asia/Kolkata", overlap: "skip" }],
      parameters: {},
      timeout_seconds: null,
      compute: "auto",
    },
  });
});

test("a refused query job keeps what was typed and says why; closing leaves the list", async ({ page }) => {
  await open(page, "/w/acme/jobs?new=query", {
    [POST]: {
      status: 409,
      json: { error: { code: "conflict", message: "A job named daily_device_stats exists.", support_id: "stub-409" } },
    },
  });
  const dialog = page.getByRole("dialog", { name: "New job" });
  await dialog.getByLabel("Query").fill("SELECT 1");
  await dialog.getByLabel("Name", { exact: true }).fill("daily_device_stats");
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(dialog.getByRole("alert")).toContainText("A job named daily_device_stats exists.");
  await expect(dialog.getByLabel("Query")).toHaveValue("SELECT 1");
  await page.keyboard.press("Escape");
  await page.getByRole("dialog", { name: "Leave without saving?" }).getByRole("button", { name: "Leave" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(page).toHaveURL(/\/w\/acme\/jobs$/);
});

test("on a phone a step is a page of its own, and the phone's Back leads to the form", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats/edit", {
    ...EDIT,
    "PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats": {
      json: { ...DAILY, current_version: 4, version: 8 },
    },
  });
  const title = page.getByRole("heading", { level: 1 });
  const row = page.getByRole("button", { name: "extract", exact: true });
  await row.click();
  await expect(title).toHaveText("extract");
  await expect(title).toBeFocused();
  await page.getByLabel("Statement 1").fill("SELECT 3");
  await page.getByRole("button", { name: "Done" }).click();
  await expect(title).toHaveText("daily_device_stats");
  await expect(row).toBeFocused();
  await row.click();
  await expect(page.getByLabel("Statement 1")).toHaveValue("SELECT 3");
  await page.goBack();
  await expect(title).toHaveText("daily_device_stats");
  await expect(page).toHaveURL(/\/edit$/);
  await expect(save(page)).toBeInViewport({ ratio: 1 });
  // A problem of a step opens it there.
  await row.click();
  await page.getByLabel("Name", { exact: true }).fill("");
  await page.getByRole("button", { name: "Done" }).click();
  await save(page).click();
  await expect(page.getByLabel("Name", { exact: true })).toBeFocused();
  await expect(page.getByLabel("Statement 1")).toBeVisible();
  await page.getByLabel("Name", { exact: true }).fill("extract");
  await page.getByRole("button", { name: "Done" }).click();
  await save(page).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_daily_device_stats$/);
  expect(stubs.sent.filter((s) => s.method === "PATCH")).toHaveLength(1);
});

for (const width of [1000, 1440]) {
  test(`a step's name is typed letter by letter at ${width} px, and names its section meanwhile`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    await open(page, "/w/acme/jobs/daily_device_stats/edit", EDIT);
    await page.getByRole("button", { name: "Add a step" }).click();
    const name = page.getByLabel("Name", { exact: true });
    await expect(name).toBeFocused();
    await name.press("ControlOrMeta+a");
    // To the page and not to the field: a letter goes to what has the focus.
    await page.keyboard.type("publish", { delay: 30 });
    await expect(fields(page, "publish").getByLabel("Name", { exact: true })).toHaveValue("publish");
    await expect(name).toBeFocused();
  });
}

test("a step is taken out, and the ones after it no longer wait for it", async ({ page }) => {
  await open(page, "/w/acme/jobs/daily_device_stats/edit", EDIT);
  await card(page, "extract").click();
  await page.getByRole("button", { name: "Remove this step" }).click();
  await expect(card(page, "extract")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Add a step" })).toBeFocused();
  await card(page, "aggregate").click();
  await expect(page.getByRole("checkbox")).toHaveCount(0);
});

test("leaving asks only when something was changed, and Stay keeps what was typed", async ({ page }) => {
  await open(page, "/w/acme/jobs/new");
  const cancel = page.getByRole("link", { name: "Cancel", exact: true });
  const ask = page.getByRole("dialog", { name: "Leave without saving?" });
  await cancel.click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs$/);
  await page.goBack();
  const name = page.getByLabel("Name", { exact: true });
  await name.fill("nightly_stats");
  await cancel.click();
  await ask.getByRole("button", { name: "Stay" }).click();
  await expect(ask).toBeHidden();
  await expect(page).toHaveURL(/\/jobs\/new$/);
  await expect(name).toHaveValue("nightly_stats");
  await page.getByRole("navigation").getByRole("link", { name: "Data", exact: true }).first().click();
  await ask.getByRole("button", { name: "Leave" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/catalog/);
});

test("a time limit of its own keeps its field while it is emptied and typed again", async ({ page }) => {
  await open(page, "/w/acme/jobs/new");
  await page.getByRole("button", { name: "Add a step" }).click();
  await page.getByLabel("Stop it after").selectOption("Other…");
  const limit = page.getByLabel("Time limit (min)");
  await limit.fill("7");
  await limit.fill("");
  await expect(limit).toBeFocused();
  await limit.pressSequentially("60");
  await expect(limit).toHaveValue("60");
  await expect(page.getByLabel("Stop it after")).toHaveValue("own");
});

for (const [what, status, error, to] of [
  ["over", 401, { code: "KRISHIV_UNAUTHENTICATED" }, /\/login\?next=/],
  [
    "short of its second step",
    403,
    { code: "permission_denied", class: "KRISHIV_SECOND_FACTOR_REQUIRED" },
    /\/enrol\?next=/,
  ],
] as const) {
  const refused = { [POST]: { status, json: { error: { ...error, message: "no", support_id: "s-1" } } } };

  test(`a session that is ${what} leads out of the job editor without a question`, async ({ page }) => {
    await open(page, "/w/acme/jobs/new", refused);
    await page.getByLabel("Name", { exact: true }).fill("nightly_stats");
    await page.getByRole("button", { name: "Add a step" }).click();
    await page.getByLabel("Statement 1").fill("SELECT 1");
    await save(page).click();
    await expect(page).toHaveURL(to);
    await expect(page.getByRole("dialog")).toHaveCount(0);
  });

  test(`a session that is ${what} leads out of the New job window without a question`, async ({ page }) => {
    await open(page, "/w/acme/jobs?new=query", refused);
    const dialog = page.getByRole("dialog", { name: "New job" });
    await dialog.getByLabel("Query").fill("SELECT 1");
    await dialog.getByLabel("Name", { exact: true }).fill("nightly_stats");
    await dialog.getByRole("button", { name: "Create" }).click();
    await expect(page).toHaveURL(to);
    await expect(page.getByRole("dialog")).toHaveCount(0);
  });
}

for (const [what, path, type] of [
  ["job editor", "/w/acme/jobs/new", (page: Page) => page.getByLabel("Name", { exact: true }).fill("nightly_stats")],
  [
    "New job window",
    "/w/acme/jobs?new=query",
    (page: Page) => page.getByRole("dialog", { name: "New job" }).getByLabel("Query").fill("SELECT 1"),
  ],
] as const) {
  test(`signing out of the ${what} asks once, before the session ends`, async ({ page }) => {
    const asked: string[] = [];
    let stay = true;
    page.on("dialog", (dialog) => {
      asked.push(`${dialog.type()}: ${dialog.message()}`);
      void (stay ? dialog.dismiss() : dialog.accept());
    });
    const ended: string[] = [];
    page.on("request", (r) => void (r.url().endsWith("/auth/sign-out") && ended.push(r.method())));
    await open(page, path);
    await type(page);
    // The window covers the menu: the palette's command, opened by its keys, works in both.
    const signOut = async () => {
      await page.keyboard.press("Control+k");
      const palette = page.getByRole("dialog", { name: "Search and commands" });
      await palette.getByRole("combobox").fill("sign out");
      await palette.getByRole("option", { name: "Sign out", exact: true }).click();
    };
    const question = "confirm: Some of your work here is not saved, and signing out loses it. Sign out?";
    await signOut();
    await expect.poll(() => asked).toEqual([question]);
    expect(ended).toEqual([]);
    await expect(page).not.toHaveURL(/\/login$/);
    stay = false;
    await signOut();
    await expect(page).toHaveURL(/\/login$/);
    expect(asked).toEqual([question, question]);
    expect(ended).toEqual(["POST"]);
  });
}

test("on a phone, leaving through More shows the question over the form", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page, "/w/acme/jobs/new");
  const name = page.getByLabel("Name", { exact: true });
  await name.fill("nightly_stats");
  const more = page.getByRole("button", { name: "More", exact: true });
  const ask = page.getByRole("dialog", { name: "Leave without saving?" });
  await more.click();
  await page.getByRole("link", { name: "Activity" }).click();
  await expect(ask).toBeVisible();
  await expect(more).toHaveAttribute("aria-expanded", "false");
  await ask.getByRole("button", { name: "Stay" }).click();
  await expect(ask).toBeHidden();
  await expect(name).toHaveValue("nightly_stats");
  await more.click();
  await page.getByRole("link", { name: "Activity" }).click();
  await ask.getByRole("button", { name: "Leave" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/activity$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Activity");
});

test("leaving while a save runs asks, and its answer does not lead away from the page chosen", async ({ page }) => {
  await open(page, "/w/acme/jobs/new");
  let answer = () => {};
  const held = new Promise<void>((done) => (answer = done));
  await page.route("**/api/v1/w/*/jobs", async (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    await held;
    await route.fulfill({ status: 201, json: CREATED });
  });
  await page.getByLabel("Name", { exact: true }).fill("nightly_stats");
  await page.getByRole("button", { name: "Add a step" }).click();
  await page.getByLabel("Statement 1").fill("SELECT 1");
  await save(page).click();
  await page.getByRole("navigation").getByRole("link", { name: "Data", exact: true }).first().click();
  const ask = page.getByRole("dialog", { name: "Leave without saving?" });
  await ask.getByRole("button", { name: "Leave" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/catalog/);
  const answered = page.waitForResponse((r) => r.request().method() === "POST" && r.url().endsWith("/jobs"));
  answer();
  await answered;
  await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
  await expect(page).toHaveURL(/\/w\/acme\/catalog/);
});

for (const [how, at] of [
  ["Escape", /\/w\/acme\/jobs$/],
  ["Back", /\?new=job$/],
] as const) {
  test(`a query job saved after ${how} does not lead to its page`, async ({ page }) => {
    await open(page, "/w/acme/jobs?new=query");
    let answer = () => {};
    const held = new Promise<void>((done) => (answer = done));
    await page.route("**/api/v1/w/*/jobs", async (route) => {
      if (route.request().method() !== "POST") return route.fallback();
      await held;
      await route.fulfill({ status: 201, json: CREATED });
    });
    const dialog = page.getByRole("dialog", { name: "New job" });
    await dialog.getByLabel("Query").fill("SELECT 1");
    await dialog.getByLabel("Name", { exact: true }).fill("nightly_stats");
    await dialog.getByRole("button", { name: "Create" }).click();
    if (how === "Escape") {
      await page.keyboard.press("Escape");
      await page.getByRole("dialog", { name: "Leave without saving?" }).getByRole("button", { name: "Leave" }).click();
    } else await dialog.getByRole("button", { name: "Back" }).click();
    await expect(page).toHaveURL(at);
    // The list is read again once the job is saved.
    const reread = page.waitForResponse((r) => r.request().method() === "GET" && /\/jobs(\?|$)/.test(r.url()));
    answer();
    await reread;
    if (how === "Escape") await page.getByRole("link", { name: "New", exact: true }).click();
    await dialog.getByRole("button", { name: "A query" }).click();
    await expect(page).toHaveURL(/\?new=query$/);
    // Empty, so that the same job is not made twice.
    await expect(dialog.getByLabel("Query")).toHaveValue("");
  });
}

/** From a job's page to the list, by the link a phone has: the menu has no entry for it yet. */
async function toList(page: Page) {
  const size = page.viewportSize();
  await page.setViewportSize({ width: 390, height: 844 });
  await page.getByRole("main").getByRole("link", { name: "Jobs", exact: true }).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs$/);
  if (size) await page.setViewportSize(size);
}

test("the window for a query asks before what is typed is lost; Stay keeps it", async ({ page }) => {
  // From another page of the console: "New" takes the place of the list in the history, so Back leads there.
  await open(page, "/w/acme/jobs/daily_device_stats");
  await toList(page);
  await page.getByRole("link", { name: "New", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "New job" });
  const ask = page.getByRole("dialog", { name: "Leave without saving?" });
  // Nothing typed: it closes at once.
  await dialog.getByRole("button", { name: "A query" }).click();
  await expect(dialog.getByLabel("Query")).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(page).toHaveURL(/\/w\/acme\/jobs$/);
  await expect(dialog).toHaveCount(0);

  await page.getByRole("link", { name: "New", exact: true }).click();
  await dialog.getByRole("button", { name: "A query" }).click();
  await dialog.getByLabel("Query").fill("SELECT 1");
  // Escape, the first window's Cancel, and the browser's Back.
  await page.keyboard.press("Escape");
  await expect(ask).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(ask).toBeHidden();
  await expect(dialog.getByLabel("Query")).toHaveValue("SELECT 1");
  await dialog.getByRole("button", { name: "Back" }).click();
  await expect(page).toHaveURL(/\?new=job$/);
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await ask.getByRole("button", { name: "Stay" }).click();
  await dialog.getByRole("button", { name: "A query" }).click();
  await expect(dialog.getByLabel("Query")).toHaveValue("SELECT 1");
  await page.goBack();
  await ask.getByRole("button", { name: "Stay" }).click();
  await expect(page).toHaveURL(/\?new=query$/);
  await expect(dialog.getByLabel("Query")).toHaveValue("SELECT 1");
  await page.keyboard.press("Escape");
  await ask.getByRole("button", { name: "Leave" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(page).toHaveURL(/\/w\/acme\/jobs$/);
});

test("the browser's Back, asked and confirmed, leaves the form behind in the history", async ({ page }) => {
  await open(page, "/w/acme/jobs/daily_device_stats");
  await toList(page);
  await page.getByRole("link", { name: "New", exact: true }).click();
  await page.getByRole("dialog", { name: "New job" }).getByRole("link", { name: "Several steps" }).click();
  await expect(page).toHaveURL(/\/jobs\/new$/);
  await page.getByLabel("Name", { exact: true }).fill("nightly_stats");
  await page.goBack();
  await page.getByRole("dialog", { name: "Leave without saving?" }).getByRole("button", { name: "Leave" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs(\?new=job)?$/);
  await page.goBack();
  await expect(page).toHaveURL(/\/jobs\/daily_device_stats$/);
});

test("on a phone the only step taken out leaves no step in the history", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page, "/w/acme/jobs");
  await page.getByRole("link", { name: "New", exact: true }).click();
  await page.getByRole("dialog", { name: "New job" }).getByRole("link", { name: "Several steps" }).click();
  await page.getByRole("button", { name: "Add a step" }).click();
  await page.getByRole("button", { name: "Remove this step" }).click();
  await expect(page.getByRole("button", { name: "Add a step" })).toBeFocused();
  await page.goBack();
  await expect(page).toHaveURL(/\/w\/acme\/jobs(\?new=job)?$/);
});

test("a parameter's value typed before its name is a change: leaving asks", async ({ page }) => {
  await open(page, "/w/acme/jobs/daily_device_stats/edit", EDIT);
  await page.getByRole("main").getByRole("button", { name: "Settings", exact: true }).click();
  await page.getByText("More options").click();
  await page.getByRole("button", { name: "Add a parameter" }).click();
  await page
    .getByLabel(/^Value of parameter/)
    .last()
    .fill("2026-11-27");
  await page.getByRole("link", { name: "Cancel", exact: true }).click();
  await expect(page.getByRole("dialog", { name: "Leave without saving?" })).toBeVisible();
});

test("what happens while the last run is going is under More options, and is sent", async ({ page }) => {
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats/edit", {
    ...EDIT,
    "PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats": {
      json: { ...DAILY, current_version: 4, version: 8 },
    },
  });
  const going = page.getByLabel("If the last run is still going");
  await expect(going).toBeHidden();
  await page.getByText("More options").click();
  await going.selectOption("Queue it");
  await expect(page.locator("summary")).toContainText("If the last run is still going: Queue it");
  // Saving is no leaving: nothing asks.
  await save(page).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_daily_device_stats$/);
  const patch = stubs.sent.find((s) => s.method === "PATCH");
  const sent = patch?.request.postDataJSON() as { definition: { triggers: { overlap: string }[] } };
  expect(sent.definition.triggers.map((t) => t.overlap)).toEqual(["queue"]);
});

/** One compute to choose, beside one that the server made for a run. */
const ONE_COMPUTE: Overrides = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes": {
    json: {
      items: COMPUTES.items.flatMap((c) =>
        c.name === "etl-m"
          ? [c]
          : c.name === "bi"
            ? [{ ...c, name: "job-0193a5b0c1d27e4f8193a5b0c1d27e4f", kind: "job" }]
            : [],
      ),
    },
  },
};
const POST_JOB: Overrides = {
  "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs": { status: 201, json: CREATED },
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_nightly_stats": { json: CREATED },
};

test("with one compute a new job runs on it, and nothing asks which", async ({ page }) => {
  const stubs = await open(page, "/w/acme/jobs?new=query", { ...ONE_COMPUTE, ...POST_JOB });
  const dialog = page.getByRole("dialog", { name: "New job" });
  const runsOn = dialog.getByRole("group", { name: "Runs on" });
  await expect(runsOn).toHaveText("Runs on etl-m");
  await expect(runsOn.getByRole("combobox")).toHaveCount(0);
  await expect(runsOn.getByRole("button")).toHaveCount(0);
  await fitsEverywhere(page, dialog, { modal: true });
  await dialog.getByLabel("Query", { exact: true }).fill("SELECT 1");
  await dialog.getByLabel("Name", { exact: true }).fill("nightly_stats");
  await dialog.getByRole("button", { name: "Create", exact: true }).click();
  await expect(page).toHaveURL(/\/jobs\/job_nightly_stats$/);
  const post = stubs.sent.find((s) => s.method === "POST" && s.path.endsWith("/jobs"));
  expect(post?.request.postDataJSON()).toMatchObject({ definition: { compute: "shared:etl-m" } });
});

test("with one compute the job editor fills it in, which is no change to ask about", async ({ page }) => {
  await open(page, "/w/acme/jobs/new", ONE_COMPUTE);
  await expect(page.getByRole("group", { name: "Runs on" })).toHaveText("Runs on etl-m");
  await page.getByRole("link", { name: "Cancel", exact: true }).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs$/);
});

test("with one compute a saved job keeps where it runs until the person moves it", async ({ page }) => {
  const saved = { ...DAILY, definition: { ...DAILY.definition, compute: "job:S" } };
  const stubs = await open(page, "/w/acme/jobs/daily_device_stats/edit", {
    ...EDIT,
    ...ONE_COMPUTE,
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/daily_device_stats": { json: saved },
    "PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats": {
      json: { ...saved, current_version: 4, version: 8 },
    },
  });
  const runsOn = page.getByRole("group", { name: "Runs on" });
  await expect(runsOn.getByText("S, made for each run")).toBeVisible();
  await expect(page.getByText("Your change is not saved yet")).toHaveCount(0);
  await runsOn.getByRole("button", { name: "Run on etl-m" }).press("Enter");
  await expect(runsOn).toHaveText("Runs on etl-m");
  await expect(runsOn.getByText("etl-m")).toBeFocused();
  await save(page).click();
  await expect(page).toHaveURL(/\/jobs\/job_daily_device_stats$/);
  const patch = stubs.sent.find((s) => s.method === "PATCH");
  expect(patch?.request.postDataJSON()).toMatchObject({ definition: { compute: "shared:etl-m" } });
});

const COMPUTES_PATH = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes";
/** One compute, which may start: `bi` of the stub was stopped by a person. */
const only = (name: string) => ({
  json: { items: COMPUTES.items.filter((c) => c.name === name).map((c) => ({ ...c, start_refusal: null })) },
});

test("a new job follows the computes there are until the person chooses", async ({ page }) => {
  const list = only("etl-m");
  const stubs = await open(page, "/w/acme/jobs?new=query", { ...POST_JOB, [`GET ${COMPUTES_PATH}`]: list });
  const dialog = page.getByRole("dialog", { name: "New job" });
  const runsOn = dialog.getByRole("group", { name: "Runs on" });
  await expect(runsOn).toHaveText("Runs on etl-m");
  // It is deleted and another one is there; the window reads the list again when the person comes back to it.
  list.json = only("bi").json;
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await expect(runsOn).toHaveText("Runs on bi");
  await dialog.getByLabel("Query", { exact: true }).fill("SELECT 1");
  await dialog.getByLabel("Name", { exact: true }).fill("nightly_stats");
  await dialog.getByRole("button", { name: "Create", exact: true }).click();
  await expect(page).toHaveURL(/\/jobs\/job_nightly_stats$/);
  const post = stubs.sent.find((s) => s.method === "POST" && s.path.endsWith("/jobs"));
  expect(post?.request.postDataJSON()).toMatchObject({ definition: { compute: "shared:bi" } });
});

test("the job editor says where the job will run also when a step is open before the computes are read", async ({
  page,
}) => {
  let read = () => {};
  const held = new Promise<void>((done) => (read = done));
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_CREATE_JOB },
    ...ONE_COMPUTE,
    ...POST_JOB,
  });
  await page.route(
    (url) => url.pathname === COMPUTES_PATH,
    async (route) => {
      await held;
      await route.fallback();
    },
  );
  await page.goto("/w/acme/jobs/new");
  await fields(page, "Settings").getByLabel("Name", { exact: true }).fill("nightly_stats");
  await page.getByRole("button", { name: "Add a step" }).click();
  await page.getByLabel("Statement 1").fill("SELECT 1");
  const row = page.getByRole("main").getByRole("listitem").filter({ hasText: "Settings" });
  await expect(row).toContainText("Every day");
  await expect(row).not.toContainText("Automatic");
  read();
  await expect(row).toContainText("etl-m");
  await save(page).click();
  await expect(page).toHaveURL(/\/jobs\/job_nightly_stats$/);
  const post = stubs.sent.find((s) => s.method === "POST" && s.path.endsWith("/jobs"));
  expect(post?.request.postDataJSON()).toMatchObject({ definition: { compute: "shared:etl-m" } });
});

test("a new job is not sent when the computes cannot be read at the save", async ({ page }) => {
  // After a 404 the name in the address may be another workspace's: the job must not go there.
  const list: Overrides[string] = { ...only("etl-m") };
  const stubs = await open(page, "/w/acme/jobs?new=query", { ...POST_JOB, [`GET ${COMPUTES_PATH}`]: list });
  const dialog = page.getByRole("dialog", { name: "New job" });
  await expect(dialog.getByRole("group", { name: "Runs on" })).toHaveText("Runs on etl-m");
  await dialog.getByLabel("Query", { exact: true }).fill("SELECT 1");
  await dialog.getByLabel("Name", { exact: true }).fill("nightly_stats");
  Object.assign(list, { status: 404, json: ERROR("KRISHIV_NOT_FOUND") });
  await dialog.getByRole("button", { name: "Create", exact: true }).click();
  await expect(dialog.getByRole("alert")).toBeVisible();
  expect(stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith("/jobs"))).toEqual([]);
});

test("a new job is offered the computes of its own workspace when the name goes to another one", async ({ page }) => {
  const [acme, beta] = WORKSPACES.items;
  const theirs = `/api/v1/w/${beta?.id}/computes`;
  const listed: Overrides[string] = { json: WORKSPACES };
  const jobs: Overrides[string] = { json: JOBS };
  const stubs = await open(page, "/w/acme/jobs/new", {
    ...POST_JOB,
    "GET /api/v1/org/workspaces": listed,
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs": jobs,
    [`GET ${theirs}`]: { json: { items: only("etl-m").json.items.map((c) => ({ ...c, name: "theirs" })) } },
  });
  const runsOn = page.getByLabel("Runs on");
  await expect(runsOn.getByRole("option", { name: "etl-m" })).toBeAttached();
  // A read answered 404 makes the page look the names up anew: acme is the other workspace now.
  Object.assign(listed, {
    json: {
      items: [
        { ...acme, name: "acme-old" },
        { ...beta, name: "acme" },
      ],
    },
  });
  Object.assign(jobs, { status: 404, json: ERROR("KRISHIV_NOT_FOUND") });
  const names = () => stubs.sent.filter((s) => s.path === "/api/v1/org/workspaces").length;
  const reads = () => stubs.sent.filter((s) => s.path === COMPUTES_PATH).length;
  const [before, read] = [names(), reads()];
  for (const later of [60_000, 120_000]) {
    await page.clock.setFixedTime(new Date(Date.parse(NOW) + later));
    await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
    await expect.poll(names).toBeGreaterThan(before);
  }
  await expect.poll(reads).toBeGreaterThan(read);
  await expect(runsOn.getByRole("option", { name: "etl-m" })).toBeAttached();
  await expect(runsOn.getByRole("option", { name: "theirs" })).toHaveCount(0);
});

test("with one compute on an engine before 0.4.0 a new job stays automatic, and the list is there", async ({
  page,
}) => {
  const old = { json: { items: only("etl-m").json.items.map((c) => ({ ...c, engine_version: "0.3.2" })) } };
  await open(page, "/w/acme/jobs?new=query", { [`GET ${COMPUTES_PATH}`]: old });
  const runsOn = page.getByRole("dialog", { name: "New job" }).getByRole("combobox", { name: "Runs on" });
  await expect(runsOn).toHaveValue("auto");
  await expect(runsOn.getByRole("option", { name: "etl-m" })).toBeAttached();
});

test("the button that moves a job to a compute with the longest name fits", async ({ page }) => {
  const saved = { ...DAILY, definition: { ...DAILY.definition, compute: "job:S" } };
  const name = "w".repeat(63);
  await open(page, "/w/acme/jobs/daily_device_stats/edit", {
    ...EDIT,
    [`GET ${COMPUTES_PATH}`]: { json: { items: only("etl-m").json.items.map((c) => ({ ...c, name })) } },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/daily_device_stats": { json: saved },
  });
  const runsOn = page.getByRole("group", { name: "Runs on" });
  await expect(runsOn.getByRole("button", { name: `Run on ${name}` })).toBeVisible();
  // The settings stand in the right section, closed below 1200 px until the person opens it: closed and opened here.
  const section = page.getByRole("button", { name: "Right section" });
  await section.click();
  await expect(runsOn).toBeHidden();
  await section.click();
  await fitsEverywhere(page, runsOn);
});

test("a saved job that names the compute in another case runs on it already: nothing to move", async ({ page }) => {
  const saved = { ...DAILY, definition: { ...DAILY.definition, compute: "shared:ETL-M" } };
  await open(page, "/w/acme/jobs/daily_device_stats/edit", {
    ...EDIT,
    ...ONE_COMPUTE,
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/daily_device_stats": { json: saved },
  });
  const runsOn = page.getByRole("group", { name: "Runs on" });
  await expect(runsOn).toHaveText("Runs on ETL-M");
  await expect(runsOn.getByRole("button")).toHaveCount(0);
});

/** Holds each read of the computes from now on; `free(i)` answers the i-th with the list as it was when it was asked. */
async function holdComputes(page: Page, list: { json: unknown }) {
  const free: (() => void)[] = [];
  await page.route(
    (url) => url.pathname === COMPUTES_PATH,
    async (route) => {
      const json = list.json;
      await new Promise<void>((done) => free.push(done));
      await route.fulfill({ json: json as object });
    },
  );
  return free;
}

test("a save does not take the answer of a read of the computes that was already on its way", async ({ page }) => {
  const list = only("etl-m");
  const stubs = await open(page, "/w/acme/jobs?new=query", { ...POST_JOB, [`GET ${COMPUTES_PATH}`]: list });
  const dialog = page.getByRole("dialog", { name: "New job" });
  await expect(dialog.getByRole("group", { name: "Runs on" })).toHaveText("Runs on etl-m");
  await dialog.getByLabel("Query", { exact: true }).fill("SELECT 1");
  await dialog.getByLabel("Name", { exact: true }).fill("nightly_stats");
  const free = await holdComputes(page, list);
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await expect.poll(() => free.length).toBe(1);
  list.json = only("bi").json;
  await dialog.getByRole("button", { name: "Create", exact: true }).click();
  await expect.poll(() => free.length).toBe(2);
  for (const answer of free) answer();
  await expect(page).toHaveURL(/\/jobs\/job_nightly_stats$/);
  const post = stubs.sent.find((s) => s.method === "POST" && s.path.endsWith("/jobs"));
  expect(post?.request.postDataJSON()).toMatchObject({ definition: { compute: "shared:bi" } });
});

/** Fills the window or the page of a new job. */
async function fill(page: Page, from: string) {
  if (from.endsWith("new")) {
    await fields(page, "Settings").getByLabel("Name", { exact: true }).fill("nightly_stats");
    await page.getByRole("button", { name: "Add a step" }).click();
    await page.getByLabel("Statement 1").fill("SELECT 1");
  } else {
    const dialog = page.getByRole("dialog", { name: "New job" });
    await dialog.getByLabel("Query", { exact: true }).fill("SELECT 1");
    await dialog.getByLabel("Name", { exact: true }).fill("nightly_stats");
  }
}

for (const from of ["/w/acme/jobs?new=query", "/w/acme/jobs/new"])
  test(`a job saved at ${from} stays in its workspace when another one is opened meanwhile`, async ({ page }) => {
    const list = only("etl-m");
    const stubs = await open(page, from, { ...POST_JOB, [`GET ${COMPUTES_PATH}`]: list });
    await fill(page, from);
    const free = await holdComputes(page, list);
    await (from.endsWith("new") ? save(page) : page.getByRole("button", { name: "Create", exact: true })).click();
    await expect.poll(() => free.length).toBe(1);
    // The browser's Back, or a second click. The form asks first, as its job is not saved yet.
    const gone = followLink(page, "/w/beta");
    await page.getByRole("button", { name: "Leave", exact: true }).click();
    await gone;
    const answer = page.waitForResponse((r) => r.request().method() === "POST" && r.url().endsWith("/jobs"));
    free[0]!();
    expect((await answer).ok()).toBe(true);
    // Time for a move to the job, which must not come.
    await page.waitForTimeout(500);
    await stubs.settled();
    await expect(page).toHaveURL(/\/w\/beta$/);
    const posts = stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith("/jobs"));
    expect(posts.map((s) => s.path)).toEqual(["/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs"]);
  });

/** From now on somebody else is signed in, as after a sign-in in another tab. Returns how often that was asked. */
async function other(page: Page): Promise<() => number> {
  let asked = 0;
  await page.route(
    (url) => url.pathname === "/api/v1/me",
    (route) => {
      asked++;
      return route.fulfill({ json: { ...ME, id: "usr_ben", name: "Ben Ito" } });
    },
  );
  return () => asked;
}

for (const from of ["/w/acme/jobs?new=query", "/w/acme/jobs/new"])
  test(`a job saved at ${from} is not made once another person is signed in`, async ({ page }) => {
    const list = only("etl-m");
    const stubs = await open(page, from, { ...POST_JOB, [`GET ${COMPUTES_PATH}`]: list });
    await fill(page, from);
    const free = await holdComputes(page, list);
    await (from.endsWith("new") ? save(page) : page.getByRole("button", { name: "Create", exact: true })).click();
    await expect.poll(() => free.length).toBe(1);
    const asked = await other(page);
    free[0]!();
    await expect.poll(asked).toBeGreaterThan(0);
    await page.waitForTimeout(500);
    expect(stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith("/jobs"))).toEqual([]);
  });

for (const from of ["/w/acme/jobs?new=query", "/w/acme/jobs/new"])
  test(`a job saved at ${from} opens in its own workspace when the name goes to another one`, async ({ page }) => {
    const id = "ws_01jde6x3rgf8xsrbaebxn7q37a";
    const list = only("etl-m");
    await open(page, from, { ...POST_JOB, [`GET ${COMPUTES_PATH}`]: list });
    await fill(page, from);
    const free = await holdComputes(page, list);
    await (from.endsWith("new") ? save(page) : page.getByRole("button", { name: "Create", exact: true })).click();
    await expect.poll(() => free.length).toBe(1);
    // Acme is the other one now, and nothing has told the page.
    const [acme, beta] = WORKSPACES.items;
    const items = [
      { ...acme, name: "acme-old" },
      { ...beta, name: "acme" },
    ];
    const names = "/api/v1/org/workspaces";
    await page.route(
      (url) => url.pathname === names,
      (route) => route.fulfill({ json: { items } }),
    );
    for (const answer of free) answer();
    await expect(page).toHaveURL(new RegExp(`/w/${id}/jobs/job_nightly_stats$`));
  });

for (const from of ["/w/acme/jobs?new=query", "/w/acme/jobs/new"])
  test(`a job written at ${from} is saved in its workspace on a second try, when the name has moved`, async ({
    page,
  }) => {
    const id = "ws_01jde6x3rgf8xsrbaebxn7q37a";
    const stubs = await open(page, from, { ...POST_JOB, [`GET ${COMPUTES_PATH}`]: only("etl-m") });
    await fill(page, from);
    const [acme, beta] = WORKSPACES.items;
    const items = [
      { ...acme, name: "acme-old" },
      { ...beta, name: "acme" },
    ];
    await page.route(
      (url) => url.pathname === "/api/v1/org/workspaces",
      (route) => route.fulfill({ json: { items } }),
    );
    // The first try fails, and its 404 makes the page forget the names it holds.
    await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
    const computes = (url: URL) => url.pathname === COMPUTES_PATH;
    await page.route(computes, (route) => route.fulfill({ status: 404, json: ERROR("KRISHIV_NOT_FOUND") }));
    const create = () =>
      from.endsWith("new") ? save(page) : page.getByRole("button", { name: "Create", exact: true });
    const refused = page.waitForResponse((r) => computes(new URL(r.url())) && r.status() === 404);
    await create().click();
    await refused;
    await expect(create()).toBeEnabled();
    await page.unroute(computes);
    await create().click();
    await expect(page).toHaveURL(new RegExp(`/w/${id}/jobs/job_nightly_stats$`));
    const posts = stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith("/jobs"));
    expect(posts.map((s) => s.path)).toEqual([`/api/v1/w/${id}/jobs`]);
  });

const CHOICES = [
  ["waits for a person to start it", { start_refusal: "stopped_by_user" }],
  ["is a registered server", { backend: "registered" }],
] as const;
for (const [why, change] of CHOICES)
  test(`the only compute is a choice while it ${why}`, async ({ page }) => {
    const stopped = { json: { items: only("etl-m").json.items.map((c) => ({ ...c, ...change })) } };
    const stubs = await open(page, "/w/acme/jobs?new=query", { ...POST_JOB, [`GET ${COMPUTES_PATH}`]: stopped });
    await fill(page, "?new=query");
    const runsOn = page.getByRole("dialog", { name: "New job" }).getByRole("combobox", { name: "Runs on" });
    await expect(runsOn).toHaveValue("auto");
    await expect(runsOn.getByRole("option", { name: "etl-m" })).toBeAttached();
    await page.getByRole("button", { name: "Create", exact: true }).click();
    await expect(page).toHaveURL(/\/jobs\/job_nightly_stats$/);
    const post = stubs.sent.find((s) => s.method === "POST" && s.path.endsWith("/jobs"));
    expect(post?.request.postDataJSON()).toMatchObject({ definition: { compute: "auto" } });
  });

test("a refusal of the only compute takes the focus and is read with it", async ({ page }) => {
  const problem = "no such compute";
  await open(page, "/w/acme/jobs?new=query", {
    [`GET ${COMPUTES_PATH}`]: only("etl-m"),
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs": {
      status: 400,
      json: ERROR("KRISHIV_JOB_DEFINITION_INVALID", [{ field: "/definition/compute", problem }]),
    },
  });
  await fill(page, "?new=query");
  await page.getByRole("button", { name: "Create", exact: true }).click();
  const runsOn = page.getByRole("dialog", { name: "New job" }).getByRole("group", { name: "Runs on" });
  await expect(runsOn).toHaveAccessibleDescription(problem);
  await expect(runsOn.getByText("etl-m")).toBeFocused();
  await expect(runsOn.getByText("etl-m")).toHaveAccessibleDescription(problem);
});
