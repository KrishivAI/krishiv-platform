// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Compare runs over the runs, their tasks and the job's versions: the spec's task "211 worked, 212 failed: why?", a
// pair with no difference, and the states (nothing to compare, the same run, a run that is gone, one that still moves,
// a deleted job).
import { expect, test, type Page } from "@playwright/test";
import { COMPARE_PAGE, fullRun, JOB_RUNS, NOW, stubApi, type Overrides } from "./stubs";

const API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const COMPARE = "/w/acme/jobs/daily_device_stats/compare";
const VERSIONS = `GET ${API}/jobs/job_daily_device_stats/versions`;
const notFound = {
  status: 404,
  json: { error: { code: "not_found", message: "no such run", support_id: "s-1" } },
};

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

test("211 worked, 212 failed: the page names the changed statement", async ({ page }) => {
  await open(page, COMPARE, { ...COMPARE_PAGE });
  // The failed run is B; A is the last run before it that succeeded.
  await expect(page).toHaveURL(/\/compare\?a=run_211&b=run_212$/);
  await expect(page.getByLabel("Run A", { exact: true })).toHaveValue("run_211");
  await expect(page.getByLabel("Run B", { exact: true })).toHaveValue("run_212");
  // The wrapper of this field has no icon, so the field draws the arrow itself.
  await expect(page.getByLabel("Run A", { exact: true })).toHaveCSS("background-image", /gradient/);
  await expect(page.getByRole("status")).toContainText(
    "Different: the outcome, the job version, the definition, the parameters, and the results of 2 tasks.",
  );
  const runs = page.getByRole("region", { name: "The two runs side by side" });
  await expect(runs.getByRole("row").filter({ hasText: "Job version" })).toContainText("Changed");
  await expect(runs.getByRole("row").filter({ hasText: "Parameter day" })).toContainText("2026-11-27");
  await expect(runs.getByRole("row").filter({ hasText: "Took" })).not.toContainText("Changed");

  const tasks = page.getByRole("region", { name: "Tasks of both runs" });
  await expect(tasks.getByRole("row").filter({ hasText: "extract" })).toContainText("Failed");
  await expect(tasks.getByRole("row").filter({ hasText: "aggregate" })).toContainText("Did not run");
  await expect(tasks).not.toContainText("prepare");
  await expect(page.getByText("2 of 3 tasks differ.")).toBeVisible();
  // What differs comes first; what is the same shows when asked.
  await expect(runs.getByRole("row").nth(1)).toContainText("Outcome");
  await expect(runs.getByRole("row").filter({ hasText: "Queued" })).toHaveCount(0);
  await page.getByLabel("Only what differs").uncheck();
  await expect(runs.getByRole("row").last()).toContainText("Queued");
  await expect(tasks.getByRole("row").filter({ hasText: "prepare" })).not.toContainText("Changed");
  await expect(tasks.getByRole("row").last()).toContainText("prepare");

  const diff = page.getByRole("region", { name: "Change of Task extract: statements" });
  await expect(diff.locator(".del")).toHaveText("  try_divide(sum(temp_c), count(*)) AS avg_temp");
  await expect(diff.locator(".add")).toHaveText("  sum(temp_c) / count(*) AS avg_temp");
  await expect(diff.locator(".ctx")).toHaveCount(2);
  await page.getByRole("button", { name: "Help: Compare runs" }).click();
  await expect(page.getByText("A change inside the file is not shown.")).toBeVisible();
});

test("the run page opens Compare runs with its run on the right", async ({ page }) => {
  await open(page, "/w/acme/jobs/daily_device_stats/runs/run_212", { ...COMPARE_PAGE });
  await page.getByRole("button", { name: "More actions: Run run_212" }).click();
  await page.getByRole("menuitem", { name: "Compare with another run" }).click();
  await expect(page).toHaveURL(/\/compare\?a=run_211&b=run_212$/);
  await expect(page.getByLabel("Run B", { exact: true })).toHaveValue("run_212");
});

test("a pair with no difference says so in one line; Swap turns the sides", async ({ page }) => {
  const stubs = await open(page, `${COMPARE}?a=run_211&b=run_212`, {
    ...COMPARE_PAGE,
    [`GET ${API}/runs/run_211`]: { json: fullRun(211, "succeeded") },
    [`GET ${API}/runs/run_212`]: { json: fullRun(212, "succeeded") },
    [`GET ${API}/runs/run_212/tasks`]: COMPARE_PAGE[`GET ${API}/runs/run_211/tasks`]!,
  });
  await expect(page.getByRole("status")).toHaveText(
    "No difference in the outcome, the version, the definition, the parameters or the tasks.",
  );
  await expect(page.getByText("No task differs.")).toBeVisible();
  // Both ran the same version, so no definition is read.
  expect(stubs.sent.filter((s) => s.path.endsWith("/versions"))).toEqual([]);
  await expect(page.getByRole("heading", { name: "Changes of the definition" })).toHaveCount(0);
  await page.getByRole("button", { name: "Swap" }).click();
  await expect(page).toHaveURL(/\?a=run_212&b=run_211$/);
  await expect(page.getByLabel("Run A", { exact: true })).toHaveValue("run_212");
  // Picking the same run on both sides asks for another one and reads nothing.
  await page.getByLabel("Run A", { exact: true }).selectOption("run_211");
  await expect(page.getByText("Run A and run B are the same run.")).toBeVisible();
});

test("a job with one run has nothing to compare; its oldest run asks for the other one", async ({ page }) => {
  const overrides: Overrides = { [`GET ${API}/runs`]: { json: { items: JOB_RUNS.items.slice(0, 1) } } };
  await open(page, COMPARE, overrides);
  await expect(page.getByRole("heading", { name: "Nothing to compare yet" })).toBeVisible();
  // stubApi reads this object on each call, so a later answer is set by changing it.
  overrides[`GET ${API}/runs`] = { json: JOB_RUNS };
  await page.goto(`${COMPARE}?b=run_211`);
  await expect(page.getByRole("heading", { name: "Choose two runs" })).toBeVisible();
  await expect(page.getByLabel("Run A", { exact: true })).toHaveValue("");
});

test("a run past the first page is still an option, and older runs can be listed", async ({ page }) => {
  const overrides: Overrides = {
    ...COMPARE_PAGE,
    [`GET ${API}/runs`]: { json: { items: [fullRun(300, "running"), fullRun(299, "failed")], next_page_token: "p2" } },
  };
  await open(page, `${COMPARE}?a=run_211&b=run_212`, overrides);
  await expect(page.getByLabel("Run A", { exact: true }).locator("option:checked")).toContainText("run_211, Succeeded");
  overrides[`GET ${API}/runs`] = { json: JOB_RUNS };
  await page.getByRole("button", { name: "Show older runs" }).click();
  await expect(page.getByLabel("Run A", { exact: true }).locator("option")).toHaveCount(4);
});

test("a run that is gone, a run that still moves, a deleted job", async ({ page }) => {
  const overrides: Overrides = { ...COMPARE_PAGE, [`GET ${API}/runs/run_211`]: notFound };
  await open(page, `${COMPARE}?a=run_211&b=run_212`, overrides);
  await expect(page.getByRole("heading", { name: "These runs cannot be compared" })).toBeVisible();

  overrides[`GET ${API}/runs/run_211`] = COMPARE_PAGE[`GET ${API}/runs/run_211`]!;
  overrides[`GET ${API}/runs/run_212`] = { json: fullRun(212, "running", { ended_at: null }) };
  await page.reload();
  await expect(page.getByRole("status")).toContainText("A run has not ended, so this can still change.");

  // The job is gone and its versions with it: the pair in the address still compares.
  overrides[`GET ${API}/jobs/daily_device_stats`] = notFound;
  overrides[VERSIONS] = notFound;
  overrides[`GET ${API}/runs/run_211`] = { json: fullRun(211, "succeeded", { job_version: null }) };
  overrides[`GET ${API}/runs/run_212`] = { json: fullRun(212, "failed", { job_version: null }) };
  await page.reload();
  await expect(page.getByRole("status")).toContainText("The definitions cannot be compared");
  await expect(page.getByRole("region", { name: "Tasks of both runs" })).toContainText("Not known");
  await page.goto(COMPARE);
  await expect(page.getByRole("heading", { name: "No such job" })).toBeVisible();
});

test("a version past the first page of the list is found; versions that fail to load can be asked again", async ({
  page,
}) => {
  const [three, two] = COMPARE_PAGE[VERSIONS]!.json.items;
  // Two runs read the list side by side, so each page is answered by its token and not by its turn.
  const overrides: Overrides = { ...COMPARE_PAGE, [VERSIONS]: { status: 500, json: { error: { code: "internal" } } } };
  await open(page, `${COMPARE}?a=run_211&b=run_212`, overrides);
  const again = page.getByRole("button", { name: "Try again" });
  await expect(again).toBeVisible();
  await page.route(`**${API}/jobs/job_daily_device_stats/versions?*`, (route) => {
    const second = new URL(route.request().url()).searchParams.get("page_token") === "v2";
    return route.fulfill({ json: second ? { items: [two] } : { items: [three], next_page_token: "v2" } });
  });
  await again.click();
  await expect(page.getByRole("region", { name: "Change of Task extract: statements" })).toBeVisible();
});
