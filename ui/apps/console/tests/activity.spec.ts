// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Activity: one page with the tabs Queries, Runs, Alerts and Health. Which tabs a person gets, that each has its own
// address, that Back returns to the tab before, and the list of every job's runs.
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

test("one heading and the tabs a person may see; the tab is the address and Back returns", async ({ page }) => {
  await open(page, "/w/acme/activity", {
    ...MONITORING_OVERRIDES,
    ...alertPages(),
    ...may("queries", "alerts", "monitoring"),
  });
  await expect(page).toHaveURL("/w/acme/queries");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Activity");
  await expect(tabs(page).getByRole("link")).toHaveText(["Queries", "Alerts", "Health", "Requests"]);
  await tabs(page).getByRole("link", { name: "Health" }).click();
  await expect(page).toHaveURL("/w/acme/monitoring");
  await expect(here(page)).toHaveText("Health");
  await expect(page.getByRole("heading", { level: 1 })).toHaveCount(1);
  await page.goBack();
  await expect(page).toHaveURL("/w/acme/queries");
  await expect(here(page)).toHaveText("Queries");
});

test("with one right left: Activity opens its page, beside the requests that everybody has", async ({ page }) => {
  await open(page, "/w/acme/activity", { ...alertPages(), ...may("alerts") });
  await expect(page).toHaveURL("/w/acme/alerts");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Activity");
  await expect(tabs(page).getByRole("link")).toHaveText(["Alerts", "Requests"]);
});

test("a person with none of the rights is told so", async ({ page }) => {
  await open(page, "/w/acme/activity", may());
  await expect(page.getByRole("heading", { name: "Nothing to show here" })).toBeVisible();
  await expect(tabs(page)).toHaveCount(0);
});

test("every job's runs in one list: a row opens the run, the filters are in the address", async ({ page }) => {
  const stubs = await open(page, "/w/acme/runs", { [RUNS]: { json: JOB_RUNS } });
  const list = page.getByRole("region", { name: "Runs of this workspace's jobs" });
  await expect(list.getByRole("row")).toHaveCount(3);
  await expect(list.getByRole("row").nth(1)).toContainText("Failed");
  await expect(list.getByRole("row").nth(1)).toContainText("4 min 2 s");
  await expect(list.getByRole("row").nth(2)).toContainText("Manual");

  await page.getByLabel("State").selectOption("failed");
  await expect(page).toHaveURL("/w/acme/runs?state=failed");
  await page.getByLabel("Started by").selectOption("manual");
  await expect(page).toHaveURL("/w/acme/runs?state=failed&trigger=manual");
  const last = () =>
    new URL(
      stubs.sent
        .filter((s) => s.path === `${WS}/runs`)
        .at(-1)
        ?.request.url() ?? "http://none",
    );
  await expect.poll(() => last().searchParams.get("trigger")).toBe("manual");
  expect(last().searchParams.get("state")).toBe("failed");
  await page.reload();
  await expect(page.getByLabel("State")).toHaveValue("failed");

  await list.getByRole("row").nth(1).getByRole("link").first().click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/[^/]+\/runs\/run_212$/);
});

test("runs: a state the server does not know is not asked for", async ({ page }) => {
  const stubs = await open(page, "/w/acme/runs?state=sleeping", { [RUNS]: { json: JOB_RUNS } });
  await expect(page.getByLabel("State")).toHaveValue("");
  const asked = stubs.sent.filter((s) => s.path === `${WS}/runs`);
  expect(asked.length).toBeGreaterThan(0);
  expect(asked.every((s) => !new URL(s.request.url()).searchParams.has("state"))).toBe(true);
});

test("runs: none yet, no match, and a list that cannot be read", async ({ page }) => {
  const overrides: Overrides = { [RUNS]: { json: { items: [] } } };
  await open(page, "/w/acme/runs", overrides);
  await expect(page.getByRole("heading", { name: "No runs yet" })).toBeVisible();
  await expect(page.getByLabel("State")).toHaveCount(0);
  await page.goto("/w/acme/runs?state=failed");
  await expect(page.getByRole("heading", { name: "No match" })).toBeVisible();
  await page.getByRole("button", { name: "Clear filters" }).click();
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

test("runs fit every width, light and dark, and are clean for a screen reader", async ({ page }) => {
  const long = fullRun(213, "succeeded", {
    job_name: "recalculate_every_customer_balance_for_the_quarter".repeat(2),
  });
  await open(page, "/w/acme/runs", { [RUNS]: { json: { items: [long, ...JOB_RUNS.items] } } });
  await expect(page.getByRole("row")).toHaveCount(4);
  await fitsEverywhere(page, page.locator(".k-page"));
});
