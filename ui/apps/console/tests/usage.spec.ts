// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Usage page: what it asks for, whose queries it says it counts, the grouping, and its empty and failed states.
import { expect, test } from "@playwright/test";
import { NOW, stubApi, USAGE } from "./stubs";

const READ = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/usage";

test.beforeEach(async ({ page }) => {
  await page.clock.setFixedTime(NOW);
});

test("the last 30 days by person, with the totals and whose queries they are", async ({ page }) => {
  await stubApi(page);
  const asked = page.waitForRequest((r) => r.url().includes("/usage?"));
  await page.goto("/w/acme/usage");
  const query = new URL((await asked).url()).searchParams;
  expect(Object.fromEntries(query)).toEqual({
    group_by: "person",
    from: "2026-10-29T17:41:00.000Z",
    to: "2026-11-28T17:41:00.000Z",
  });
  await expect(page.getByText("Everyone's queries, because you are an admin of this workspace.")).toBeVisible();
  await expect(page.locator(".k-stats dd").first()).toHaveText("18,240");
  const rows = page.getByRole("region", { name: "Usage by Person" }).locator("tbody tr");
  await expect(rows).toHaveCount(3);
  await expect(rows.first()).toContainText("Asha Rao");
  await expect(rows.nth(1)).toContainText("Service principal");
});

test("a period and a grouping are read again and kept in the address", async ({ page }) => {
  await stubApi(page);
  await page.goto("/w/acme/usage");
  await page.getByLabel("Group by").selectOption("job");
  await expect(page).toHaveURL(/\/usage\?by=job$/);
  await expect(page.getByRole("region", { name: "Usage by Job" })).toContainText("Not from a job");
  const asked = page.waitForRequest((r) => r.url().includes("from=2026-10-01"));
  await page.getByLabel("Period").selectOption("last");
  expect(new URL((await asked).url()).searchParams.get("to")).toBe("2026-11-01T00:00:00.000Z");
  await expect(page).toHaveURL(/\/usage\?period=last&by=job$/);
});

test("a member is told the figures are only their own", async ({ page }) => {
  await stubApi(page, { [READ]: { json: { ...USAGE, scope: "own" } } });
  await page.goto("/w/acme/usage");
  await expect(page.getByText("Only your own queries. An admin of this workspace sees everyone's.")).toBeVisible();
});

test("a cut answer says so, and the rows come fifty at a time", async ({ page }) => {
  const groups = Array.from({ length: 60 }, (_, i) => ({
    ...USAGE.totals,
    queries: 100 - i,
    person: `usr_${i}`,
    person_name: `Person ${i}`,
  }));
  await stubApi(page, { [READ]: { json: { ...USAGE, groups, truncated: true } } });
  await page.goto("/w/acme/usage");
  const table = page.getByRole("region", { name: "Usage by Person" });
  await expect(table.locator("tbody tr")).toHaveCount(50);
  await expect(
    page.getByText("Only 60 groups are listed, and not always the largest. The totals count every query."),
  ).toBeVisible();
  await table.getByRole("button", { name: "Show more" }).click();
  await expect(table.locator("tbody tr")).toHaveCount(60);
  await expect(table.getByRole("button", { name: "Show more" })).toHaveCount(0);
});

test("no query in the period", async ({ page }) => {
  const totals = { queries: 0, wall_ns: 0, cpu_ns: 0, bytes_scanned: 0 };
  await stubApi(page, { [READ]: { json: { ...USAGE, totals, groups: [] } } });
  await page.goto("/w/acme/usage");
  await expect(page.getByRole("heading", { name: "No queries ended in this period" })).toBeVisible();
  await expect(page.getByRole("table")).toHaveCount(0);
});

test("a failed read offers Retry", async ({ page }) => {
  await stubApi(page, {
    [READ]: { status: 400, json: { error: { code: "invalid_argument", message: "The range is too long." } } },
  });
  await page.goto("/w/acme/usage");
  await expect(page.getByRole("alert")).toContainText("The range is too long.");
});
