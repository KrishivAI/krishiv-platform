// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Activity: one page with the tabs All, Queries, Runs, Alerts and Requests. Which tabs a person gets, that each has its
// own address, what All puts together, the search and its rows, and the runs of every job.
import { expect, test, type Page } from "@playwright/test";
import { alertPages } from "./alerts-stubs";
import { CAPABILITIES, fullRun, JOB_RUNS, MONITORING_OVERRIDES, NOW, stubApi, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const WS = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const RUNS = `GET ${WS}/runs`;

const may = (...pages: string[]): Overrides => ({
  [`GET ${WS}/me/capabilities`]: { json: { ...CAPABILITIES, pages: ["home", ...pages] } },
});

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}
const tabs = (page: Page) => page.getByRole("navigation", { name: "Activity", exact: true });
const here = (page: Page) => tabs(page).locator("[aria-current=page]");

const region = (page: Page, name: string) => page.getByRole("region", { name, exact: true });
const row = (page: Page, text: string | RegExp) => page.locator("li.k-item").filter({ hasText: text });
const wide = (page: Page) => page.setViewportSize({ width: 1440, height: 900 });

test("one heading and the tabs a person may see; the tab is the address and Back returns", async ({ page }) => {
  await open(page, "/w/acme/activity", {
    ...MONITORING_OVERRIDES,
    ...alertPages(),
    ...may("queries", "alerts", "monitoring"),
  });
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Activity");
  await expect(tabs(page).getByRole("link")).toHaveText(["All", "Queries", "Alerts", "Requests"]);
  await expect(here(page)).toHaveText("All");
  await tabs(page).getByRole("link", { name: "Alerts" }).click();
  await expect(page).toHaveURL("/w/acme/alerts");
  await expect(here(page)).toHaveText("Alerts");
  await expect(page.getByRole("heading", { level: 1 })).toHaveCount(1);
  await page.goBack();
  await expect(page).toHaveURL("/w/acme/activity");
  await expect(here(page)).toHaveText("All");

  // How the system is, is no tab: it is behind "…", for whoever may see it.
  await page.getByRole("button", { name: "More actions: Activity" }).click();
  await page.getByRole("menuitem", { name: "Health" }).click();
  await expect(page).toHaveURL("/w/acme/monitoring");
});

test("without the right to see the health there is no menu for it", async ({ page }) => {
  await open(page, "/w/acme/activity", { ...alertPages(), ...may("alerts") });
  await expect(tabs(page).getByRole("link")).toHaveText(["All", "Alerts", "Requests"]);
  await expect(page.getByRole("button", { name: /^More actions/ })).toHaveCount(0);
});

test("a person with no rights here has the requests, which everybody has", async ({ page }) => {
  await open(page, "/w/acme/activity", may());
  await expect(page).toHaveURL(/tab=requests/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Requests");
  await expect(tabs(page)).toHaveCount(0);
});

test("All puts queries, runs, alerts and requests together: what runs now, then by day", async ({ page }) => {
  await wide(page);
  await open(page, "/w/acme/activity", {
    ...alertPages(),
    [RUNS]: { json: JOB_RUNS },
    ...may("queries", "jobs", "alerts"),
  });
  await expect(region(page, "Running now")).toContainText("percentile");
  await expect(region(page, "Today")).toContainText("Which devices reported late yesterday?");
  await expect(region(page, "Today")).toContainText("Late orders");
  // An alert without a problem did not happen: it is on its own tab only.
  await expect(row(page, "Empty shops")).toHaveCount(0);
  // The newest first, as the headings say.
  const heads = await page.locator(".ac-section h2").allTextContents();
  expect(heads.indexOf("Running now")).toBeLessThan(heads.indexOf("Today"));
});

test("Find and Only problems keep the rows that fit, and Show all brings the rest back", async ({ page }) => {
  await wide(page);
  await open(page, "/w/acme/queries");
  await expect(row(page, "Which devices reported late yesterday?")).toBeVisible();
  await page.getByLabel("Only problems").check();
  await expect(row(page, "device_stats")).toBeVisible();
  await expect(row(page, "Which devices reported late yesterday?")).toHaveCount(0);
  await page.getByLabel("Only problems").uncheck();
  const find = page.getByRole("searchbox", { name: "Find a person, table or job" });
  await find.fill("LATE yesterday");
  await expect(page.locator("li.k-item")).toHaveCount(1);
  await find.fill("nothing has this");
  await expect(page.getByRole("heading", { name: "Nothing found" })).toBeVisible();
  await page.getByRole("button", { name: "Show all" }).click();
  await expect(find).toHaveValue("");
  await expect(row(page, "device_stats")).toBeVisible();
});

test("a row opens beside the list, by the keyboard too, and Close gives the focus back", async ({ page }) => {
  await wide(page);
  await open(page, "/w/acme/queries");
  const name = row(page, "Which devices reported late yesterday?").getByRole("button");
  await name.focus();
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/open=query/);
  const side = page.getByRole("complementary", { name: "Query" });
  await expect(side).toContainText("Which devices reported late yesterday?");
  await expect(name).toHaveAttribute("aria-current", "true");
  await fitsEverywhere(page, page.locator(".k-page"), { from: 1440 });
  await wide(page);
  await side.getByRole("button", { name: "Close" }).click();
  await expect(side).toHaveCount(0);
  await expect(page).toHaveURL("/w/acme/queries");
  await expect(name).toBeFocused();
});

test("on a phone a row opens a page of its own, and Back is the list", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page, "/w/acme/queries");
  await expect(page.getByRole("searchbox", { name: "Find a person, table or job" })).toHaveCount(0);
  await row(page, "Which devices reported late yesterday?").getByRole("button").click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Query");
  await expect(page.locator("li.k-item")).toHaveCount(0);
  await expect(page.getByRole("link", { name: "Activity" }).first()).toBeVisible();
  await page.goBack();
  await expect(page).toHaveURL("/w/acme/queries");
  await expect(row(page, "Which devices reported late yesterday?")).toBeVisible();
});

test("one kind that cannot be read says so, and the others stay", async ({ page }) => {
  const overrides: Overrides = {
    ...alertPages(),
    ...may("queries", "alerts"),
    [`GET ${WS}/alerts`]: { status: 500, json: { error: { code: "internal", message: "down" } } },
  };
  await open(page, "/w/acme/activity", overrides);
  await expect(page.getByText("The alerts could not be read")).toBeVisible({ timeout: 15_000 });
  await expect(row(page, "Which devices reported late yesterday?")).toBeVisible();
  Object.assign(overrides, alertPages());
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(row(page, "Late orders")).toBeVisible();
  await expect(page.getByText("The alerts could not be read")).toHaveCount(0);
});

test("every job's runs: a row opens the run, and a link's filters can be taken off", async ({ page }) => {
  const stubs = await open(page, "/w/acme/runs?state=failed&trigger=manual", {
    [RUNS]: { json: JOB_RUNS },
    ...may("jobs"),
  });
  const last = () =>
    new URL(
      stubs.sent
        .filter((s) => s.path === `${WS}/runs`)
        .at(-1)
        ?.request.url() ?? "http://none",
    ).searchParams;
  expect(last().get("state")).toBe("failed");
  expect(last().get("trigger")).toBe("manual");
  await page.getByRole("button", { name: "Remove the filter: Manual" }).click();
  await expect(page).toHaveURL("/w/acme/runs?state=failed");
  await expect.poll(() => last().has("trigger")).toBe(false);
  await page.getByRole("button", { name: "Remove the filter: Failed" }).click();
  await expect(page).toHaveURL("/w/acme/runs");

  await expect(page.locator("li.k-item")).toHaveCount(2);
  await expect(page.locator("li.k-item").filter({ hasText: "Failed after" })).toHaveCount(1);
  await page.locator("li.k-item").filter({ hasText: "Failed after" }).getByRole("link").click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/[^/]+\/runs\/run_212$/);
});

test("runs: a state the server does not know is not asked for", async ({ page }) => {
  const stubs = await open(page, "/w/acme/runs?state=sleeping", { [RUNS]: { json: JOB_RUNS } });
  await expect(page.locator("li.k-item")).toHaveCount(2);
  await expect(page.getByRole("button", { name: /^Remove the filter/ })).toHaveCount(0);
  const asked = stubs.sent.filter((s) => s.path === `${WS}/runs`);
  expect(asked.length).toBeGreaterThan(0);
  expect(asked.every((s) => !new URL(s.request.url()).searchParams.has("state"))).toBe(true);
});

test("runs: none yet, no match, and a list that cannot be read", async ({ page }) => {
  const overrides: Overrides = { [RUNS]: { json: { items: [] } } };
  await open(page, "/w/acme/runs", overrides);
  await expect(page.getByRole("heading", { name: "No runs yet" })).toBeVisible();
  await page.goto("/w/acme/runs?state=failed");
  await expect(page.getByRole("heading", { name: "Nothing found" })).toBeVisible();
  await page.getByRole("button", { name: "Show all" }).click();
  await expect(page).toHaveURL("/w/acme/runs");
  await expect(page.getByRole("heading", { name: "No runs yet" })).toBeVisible();
  overrides[RUNS] = {
    status: 403,
    json: { error: { code: "forbidden", class: "PERMISSION_DENIED", message: "refused" } },
  };
  await page.goto("/w/acme/runs");
  await expect(page.getByRole("alert").first()).toBeVisible();
  await expect(page.getByRole("heading", { name: "No runs yet" })).toHaveCount(0);
});

test("the list fits every width, light and dark, and is clean for a screen reader", async ({ page }) => {
  const long = fullRun(213, "succeeded", {
    job_name: "recalculate_every_customer_balance_for_the_quarter".repeat(2),
  });
  await open(page, "/w/acme/activity", {
    ...alertPages(),
    [RUNS]: { json: { items: [long, ...JOB_RUNS.items] } },
    ...may("queries", "jobs", "alerts"),
  });
  await expect(row(page, "recalculate_every_customer")).toBeVisible();
  await fitsEverywhere(page, page.locator(".k-page"));
});
