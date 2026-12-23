// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What was changed in the workspace outside a project since its target was deployed.
import { expect, test, type Page } from "@playwright/test";
import { DRIFT_SERVED } from "../src/lib/projects/served";
import { NOW, stubApi, type Overrides } from "./stubs";
import { deployment, DRIFT } from "./stubs-projects";

test.skip(!DRIFT_SERVED, "VC3-S: the drift route is not served yet");

const TARGET = "/w/acme/projects/sales/targets/prod";
const API = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/projects/sales/targets/prod/drift";

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

test("from a target to each field that differs, and on to the job", async ({ page }) => {
  await open(page, TARGET);
  await page.getByRole("link", { name: "Changes outside the project" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Changes outside the project");
  await expect(page.getByText("4 objects were changed outside the project.")).toBeVisible();
  await expect(page.locator(".k-callout--warn")).toContainText("partly applied");
  const table = page.getByRole("region", { name: "Objects changed outside the project" });
  await expect(table.getByRole("row")).toHaveCount(6);
  const cells = (n: number) => table.getByRole("row").nth(n).getByRole("cell");
  await expect(cells(1)).toHaveText(["job/daily_device_stats", "schedule", "0 6 * * *", "0 7 * * *"]);
  await expect(cells(2)).toHaveText(["job/daily_device_stats", "timeout_seconds", "Not set", "3600"]);
  await expect(cells(3)).toHaveText(["schema/staging", "—", "—", "Deleted"]);
  await expect(cells(4)).toHaveText(["secret/warehouse_password", "value", "Not shown", "Not shown"]);
  await expect(cells(5).nth(3)).toContainText("decimal(18,2)");
  await expect(table.getByRole("link")).toHaveCount(2);
  await table.getByRole("link").first().click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_daily_device_stats$/);
});

test("nothing differs, and checking again asks again", async ({ page }) => {
  const done = { ...DRIFT, deployment: deployment(3), items: [] };
  const stubs = await open(page, `${TARGET}/drift`, { [API]: { json: done } });
  await expect(page.getByText("No changes outside the project")).toBeVisible();
  await expect(page.locator(".k-callout")).toHaveCount(0);
  const asked = () => stubs.sent.filter((s) => s.path.endsWith("/drift")).length;
  const before = asked();
  await page.getByRole("button", { name: "Check again" }).click();
  await expect.poll(asked).toBe(before + 1);
});

test("a value marked as hidden is never written, whatever comes with it", async ({ page }) => {
  const fields = [{ name: "value", hidden: true, deployed: "old-token", now: "new-token".repeat(40) }];
  const items = [{ address: "secret/a", object_id: "sec_a", change: "edited", fields }];
  await open(page, `${TARGET}/drift`, { [API]: { json: { ...DRIFT, items } } });
  await expect(page.getByRole("cell", { name: "Not shown" })).toHaveCount(2);
  expect(await page.content()).not.toMatch(/old-token|new-token/);
  await expect(page.getByRole("button", { name: "Show whole values" })).toHaveCount(0);
});

test("a long value is cut around the difference, and shown whole when asked", async ({ page }) => {
  const same = "select 1 as x, ".repeat(40);
  const fields = [{ name: "sql", hidden: false, deployed: `${same}2 as y`, now: `${same}3 as y` }];
  const items = [{ address: "job/a", object_id: "job_a", change: "edited", fields }];
  await open(page, `${TARGET}/drift`, { [API]: { json: { ...DRIFT, items } } });
  const now = page.getByRole("region", { name: "Objects changed" }).locator("code").nth(1);
  await expect(now).toHaveText(/^….*3 as y$/);
  const button = page.getByRole("button", { name: "Show whole values: job/a sql" });
  await button.click();
  await expect(now).toHaveText(`${same}3 as y`);
  // The button stays, keeps the focus and cuts the value again.
  const shorten = page.getByRole("button", { name: "Shorten values: job/a sql" });
  await expect(shorten).toBeFocused();
  await shorten.click();
  await expect(now).toHaveText(/^….*3 as y$/);
});

test("a check that fails says so and keeps what was found", async ({ page }) => {
  await open(page, `${TARGET}/drift`);
  await expect(page.getByText("4 objects were changed")).toBeVisible();
  await page.route("**/targets/prod/drift*", (r) => r.fulfill({ status: 503, json: {} }));
  await page.getByRole("button", { name: "Check again" }).click();
  await expect(page.getByRole("button", { name: "Try again" })).toBeVisible();
  await expect(page.getByText("4 objects were changed")).toBeVisible();
});

test("nothing is deployed yet", async ({ page }) => {
  await open(page, `${TARGET}/drift`, { [API]: { json: { ...DRIFT, deployment: null, items: [] } } });
  await expect(page.getByText("Nothing is deployed here yet, so there is nothing to compare with.")).toBeVisible();
  await expect(page.getByRole("button", { name: "Check again" })).toHaveCount(0);
});

test("a later check that fails is said where nothing was deployed", async ({ page }) => {
  await open(page, `${TARGET}/drift`, { [API]: { json: { ...DRIFT, deployment: null, items: [] } } });
  await expect(page.getByText("Nothing is deployed here yet")).toBeVisible();
  await page.getByRole("link", { name: "sales / prod" }).click();
  await page.route("**/targets/prod/drift*", (r) => r.fulfill({ status: 503, json: {} }));
  await page.getByRole("link", { name: "Changes outside the project" }).click();
  await expect(page.getByRole("button", { name: "Try again" })).toBeVisible();
  await expect(page.getByText("Nothing is deployed here yet")).toBeVisible();
});

test("a deployment is being applied", async ({ page }) => {
  const busy = deployment(3, { state: "applying", outcome: null, ended_at: null });
  await open(page, `${TARGET}/drift`, { [API]: { json: { ...DRIFT, deployment: busy } } });
  await expect(page.getByText("A deployment is being applied.")).toBeVisible();
});

test("a target the caller may not use reads as none", async ({ page }) => {
  await open(page, `${TARGET}/drift`, { [API]: { status: 404, json: {} } });
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("No such target");
  await expect(page.getByRole("link", { name: "All projects" })).toBeVisible();
});

test("the person stays in the request and in the way back", async ({ page }) => {
  const stubs = await open(page, `${TARGET}/drift?person=usr_priya`);
  expect(stubs.sent.some((s) => s.request.url().endsWith("/drift?person=usr_priya"))).toBe(true);
  await expect(page.getByRole("link", { name: "sales / prod" })).toHaveAttribute("href", /prod\?person=usr_priya$/);
});
