// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Projects: the targets, a target's current deployment and history, another person's row, a deployment's failure and
// files, and a managed job, which its project changes and the console does not.
import { expect, test, type Page } from "@playwright/test";
import { job, NOW, stubApi, type Overrides } from "./stubs";
import { deployment, DETAIL, PARTIAL, PROD, RAVI } from "./stubs-projects";

const API = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const PROD_API = `${API}/projects/sales/targets/prod`;
const PROD_PAGE = "/w/acme/projects/sales/targets/prod";

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

test("from Jobs to a target and the deployment that failed, then to its job", async ({ page }) => {
  await open(page, "/w/acme/jobs");
  await page.getByRole("button", { name: "More actions: Jobs" }).click();
  await page.getByRole("menuitem", { name: "Projects", exact: true }).click();
  const list = page.getByRole("region", { name: "List of projects and their targets" });
  const dev = list.getByRole("row").filter({ hasText: "sales / dev" });
  await expect(dev).toContainText("You have not deployed it");
  await expect(dev).toContainText("2 people");
  await expect(dev).toContainText("1 no longer active");
  // The newest one ended partly applied: the list knows only that there is one, so it claims no success.
  await expect(list.getByRole("row").filter({ hasText: "sales / prod" })).toContainText("Has a deployment");
  await expect(list.locator(".k-badge--ok")).toHaveCount(0);
  await list.getByRole("link", { name: "sales / prod" }).click();

  await expect(page.getByRole("heading", { level: 1 })).toHaveText("sales, target prod");
  const history = page.getByRole("region", { name: "Deployments of this target, newest first" });
  await expect(history.getByRole("row")).toHaveCount(4);
  const newest = history.getByRole("row").nth(1);
  await expect(newest).toContainText("Partly applied");
  await expect(newest).toContainText("Current");
  await newest.getByRole("link", { name: "c3c3c3c3c3c3" }).click();

  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Deployment c3c3c3c3c3c3");
  const failure = page.locator(".jb-failure");
  await expect(failure).toContainText("job/daily_device_stats");
  await expect(failure).toContainText("KRISHIV_COMPUTE_NOT_FOUND");
  await expect(failure).toContainText("The compute nightly does not exist.");
  await expect(page.getByRole("link", { name: "table/orders" })).toHaveCount(0);
  await page.getByRole("link", { name: "job/daily_device_stats" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_daily_device_stats$/);
});

test("no projects yet", async ({ page }) => {
  await open(page, "/w/acme/projects", { [`${API}/projects`]: { json: { items: [], next_page_token: null } } });
  await expect(page.getByText("No projects yet")).toBeVisible();
});

test("a target the caller may not use reads as none", async ({ page }) => {
  await open(page, PROD_PAGE, {
    [PROD_API]: { status: 404, json: {} },
    [`${PROD_API}/deployments`]: { status: 404, json: {} },
  });
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("No such target");
  await expect(page.getByRole("link", { name: "All projects" })).toBeVisible();
});

test("an admin opens another person's row, and the person stays in the links", async ({ page }) => {
  const stubs = await open(page, "/w/acme/projects/sales/targets/dev");
  await expect(page.getByText("You have not deployed this target yet. Each person has their own.")).toBeVisible();
  await page.getByRole("link", { name: /^People/ }).click();
  await expect(page).toHaveURL(/\?tab=people$/);
  await page.getByRole("link", { name: "Priya Shah" }).click();
  await expect(page.getByText("You are looking at Priya Shah's deployments of this target.")).toBeVisible();
  await expect(page.getByRole("link", { name: "d4d4d4d4d4d4" }).first()).toHaveAttribute(
    "href",
    /\/deployments\/pdep_4\?person=usr_priya$/,
  );
  expect(stubs.sent.some((s) => s.request.url().endsWith("/targets/dev?person=usr_priya"))).toBe(true);
  await page.getByRole("link", { name: "Show yours" }).click();
  await expect(page).toHaveURL(/\/targets\/dev$/);
});

test("jobs that run as someone no longer active are warned of", async ({ page }) => {
  await open(page, PROD_PAGE, { [PROD_API]: { json: { ...PROD, current: { ...PARTIAL, run_as: RAVI } } } });
  await expect(page.locator(".k-callout--warn")).toContainText("Ravi Iyer is no longer active");
});

test("the version before is text, and the deployment a rollback went back to is a link", async ({ page }) => {
  const back = { json: { ...DETAIL, rollback_to: "pdep_1" } };
  await open(page, `${PROD_PAGE}/deployments/pdep_3`, { [`${PROD_API}/deployments/pdep_3`]: back });
  const facts = page.locator(".jb-facts");
  await expect(page.locator(".k-facts")).toContainText("Version before");
  await expect(page.locator(".k-facts")).toContainText("b2b2b2b2b2b2");
  await expect(facts.getByRole("link")).toHaveCount(1);
  await expect(facts.getByRole("link", { name: "The deployment it went back to" })).toHaveAttribute(
    "href",
    /\/targets\/prod\/deployments\/pdep_1$/,
  );
});

test("a deployment being applied says how far it is, and reads again until it ends", async ({ page }) => {
  const live = deployment(3, { state: "applying", outcome: null, ended_at: null });
  const overrides: Overrides = { [`${PROD_API}/deployments/pdep_3`]: { json: { ...DETAIL, ...live } } };
  await stubApi(page, overrides);
  await page.goto(`${PROD_PAGE}/deployments/pdep_3`);
  const state = page.getByRole("status").filter({ hasText: "Applying" });
  await expect(state).toContainText("1 of 3");
  overrides[`${PROD_API}/deployments/pdep_3`] = { json: { ...DETAIL, state: "done", outcome: "done" } };
  await expect(page.getByRole("status").filter({ hasText: "Done" })).toBeVisible({ timeout: 15_000 });
});

test("the files of a deployment download, and say when they are removed", async ({ page }) => {
  const path = `${PROD_PAGE}/deployments/pdep_3`;
  await open(page, path);
  const download = page.waitForEvent("download");
  await page.getByRole("button", { name: /Download/ }).click();
  expect((await download).suggestedFilename()).toBe("sales-prod-c3c3c3c3c3c3.tar");

  await page.unrouteAll({ behavior: "ignoreErrors" });
  await open(page, path, { [`${PROD_API}/deployments/pdep_3`]: { json: { ...DETAIL, stored: false } } });
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Deployment c3c3c3c3c3c3");
  await expect(page.getByRole("button", { name: /Download/ })).toHaveCount(0);
});

test("a job that a project deploys says so, and its Edit page is read-only", async ({ page }) => {
  const managed = job("daily_device_stats", ["succeeded"], { managed_by: "project:ptgt_1" });
  const overrides: Overrides = {
    [`${API}/jobs`]: { json: { items: [managed] } },
    [`${API}/jobs/daily_device_stats`]: { json: managed },
  };
  await open(page, "/w/acme/jobs", overrides);
  const row = page.getByRole("list", { name: "List of jobs" }).getByRole("listitem");
  await expect(row.filter({ hasText: "daily_device_stats" })).toContainText("Managed by a project");
  await page.goto("/w/acme/jobs/daily_device_stats/edit");
  await expect(page.getByRole("textbox").first()).toBeDisabled();
});

test("the Edit page of a managed job offers a working Reload when its form does not load", async ({ page }) => {
  const managed = job("daily_device_stats", ["succeeded"], { managed_by: "project:ptgt_1" });
  // The page asks for the job once its own code is there; the form's code is what it loads after that.
  let failing = false;
  let refuse = true;
  page.on("request", (request) => {
    if (new URL(request.url()).pathname.endsWith("/jobs/daily_device_stats")) failing = refuse;
  });
  const isChunk = (url: URL) => url.pathname.startsWith("/_app/immutable/") && url.pathname.endsWith(".js");
  await page.route(isChunk, (route) => (failing ? route.abort() : route.continue()));
  await open(page, "/w/acme/jobs/daily_device_stats/edit", {
    [`${API}/jobs`]: { json: { items: [managed] } },
    [`${API}/jobs/daily_device_stats`]: { json: managed },
  });
  // The steps and the fields beside them are two parts: each says it in its own place.
  const notLoaded = { name: "This part of the page did not load" };
  await expect(page.getByRole("main").getByRole("heading", notLoaded)).toBeVisible();
  const fields = page.getByRole("complementary", { name: "Settings" });
  await expect(fields.getByRole("heading", notLoaded)).toBeVisible();
  failing = refuse = false;
  await fields.getByRole("button", { name: "Reload" }).click();
  await expect(page.getByRole("textbox").first()).toBeDisabled();
});
