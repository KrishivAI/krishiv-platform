// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Usage page: what it asks for, whose queries it says it counts, the grouping (teams and cost tags too), the hours
// and cost with what is missing from them, and its empty and failed states.
import { expect, test } from "@playwright/test";
import { FORECAST, NOW, stubApi, USAGE } from "./stubs";
import { fitsEverywhere } from "./widths";

const READ = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/usage";
const FORECAST_READ = `${READ}/forecast`;

test.beforeEach(async ({ page }) => {
  await page.clock.setFixedTime(NOW);
});

test("the last 30 days by person, with the totals and whose queries they are", async ({ page }) => {
  await stubApi(page);
  const asked = page.waitForRequest((r) => r.url().includes("group_by=person"));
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
  await expect(rows).toHaveCount(4);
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
    kind: "value",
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

test("compute hours, core hours and cost, with the time no query used last", async ({ page }) => {
  await stubApi(page);
  await page.goto("/w/acme/usage");
  await expect(page.locator(".k-stats dd")).toHaveText([/18,240/, /./, /./, /./, "412.5", "6,600", "825,000"]);
  const table = page.getByRole("region", { name: "Usage by Person" });
  await expect(table.getByRole("columnheader")).toHaveText([
    "Person",
    "Queries",
    "Time",
    "CPU time",
    "Data read",
    "Compute hours",
    "Core hours",
    "Cost",
  ]);
  const idle = table.locator("tbody tr").last();
  await expect(idle).toContainText("Free compute time");
  await expect(idle).toContainText("Computes ran with no query on them");
  await expect(idle.getByRole("cell").last()).toHaveText("229,000");
  await expect(page.locator(".us-notes li")).toHaveText([
    "Cost is at today's rates, in the smallest unit of your operator's currency.",
    "The last hours of this period can still change.",
  ]);
});

test("a size with no rate leaves a dash, never a zero, and is named", async ({ page }) => {
  const [first, ...rest] = USAGE.groups;
  const groups = [{ ...first, cost: undefined }, ...rest];
  await stubApi(page, { [READ]: { json: { ...USAGE, groups, cost_missing_sizes: ["L", "XL"], is_final: true } } });
  await page.goto("/w/acme/usage");
  const row = page.getByRole("row", { name: /nightly-stats/ });
  await expect(row.getByRole("cell").last()).toHaveText("—");
  await expect(page.getByText("Some cost is missing, because these sizes have no rate: L and XL.")).toBeVisible();
  await expect(page.getByText("The last hours of this period can still change.")).toHaveCount(0);
});

test("an admin reads what the month is expected to cost, and from how many days", async ({ page }) => {
  await stubApi(page);
  await page.goto("/w/acme/usage");
  await expect(page.getByText("Expected this month: about €8,250", { exact: true })).toBeVisible();
  await expect(page.getByText("From the median daily cost of the last 7 days,")).toBeVisible();

  await stubApi(page, { [FORECAST_READ]: { json: { ...FORECAST, pace_days: 4 } } });
  await page.reload();
  await expect(page.getByText("From the median daily cost of the last 4 days,")).toBeVisible();
});

test("with no expected cost the page names the sizes with no rate, and is silent about a young month", async ({
  page,
}) => {
  const none = { ...FORECAST, expected: null, pace_days: null };
  const noRate = { ...none, spent: null, reason: "no_rate", cost_missing_sizes: ["L", "XL"] };
  await stubApi(page, { [FORECAST_READ]: { json: noRate } });
  await page.goto("/w/acme/usage");
  await expect(page.getByText("because these sizes have no rate: L and XL. Your operator sets rates")).toBeVisible();

  await stubApi(page, { [FORECAST_READ]: { json: { ...none, reason: "month_too_young" } } });
  const answered = page.waitForResponse((r) => r.url().endsWith("/usage/forecast"));
  await page.reload();
  await answered;
  await expect(page.getByRole("region", { name: "Usage by Person" })).toBeVisible();
  await expect(page.getByText(/expected (cost of )?this month/i)).toHaveCount(0);
});

test("a member's page does not ask for the expected cost", async ({ page }) => {
  let asked = 0;
  page.on("request", (r) => (asked += r.url().endsWith("/usage/forecast") ? 1 : 0));
  await stubApi(page, { [READ]: { json: { ...USAGE, scope: "own" } } });
  await page.goto("/w/acme/usage");
  await expect(page.getByRole("region", { name: "Usage by Person" })).toBeVisible();
  await expect(page.locator(".us-day")).toBeVisible();
  expect(asked).toBe(0);
});

test("a compute that is not metered says so in place of its hours and cost", async ({ page }) => {
  const own = { ...USAGE.totals, kind: "value", compute: "cmp_own", compute_name: "on-prem" };
  const groups = [{ ...own, compute_hours: undefined, core_hours: undefined, cost: undefined }];
  const json = { ...USAGE, group_by: ["compute"], groups, not_metered_computes: [{ id: "cmp_own", name: "on-prem" }] };
  await stubApi(page, { [READ]: { json } });
  await page.goto("/w/acme/usage?by=compute");
  const row = page.getByRole("row", { name: /on-prem/ });
  await expect(row.getByText("Not metered", { exact: true })).toBeVisible();
  await expect(row.getByRole("cell").last()).toHaveText("—");
  await expect(page.getByText("Not metered, so in no hours and no cost here: on-prem.")).toBeVisible();
});

test("an answer with no hours says why, and has no columns for them", async ({ page }) => {
  const bare = { queries: 4, wall_ns: 1e9, cpu_ns: 1e9, bytes_scanned: 1024 };
  const groups = [{ ...bare, kind: "value", person: "usr_asha", person_name: "Asha Rao" }];
  await stubApi(page, { [READ]: { json: { ...USAGE, basis: "queries", totals: bare, groups } } });
  await page.goto("/w/acme/usage?period=last");
  await expect(
    page.getByText("Compute hours and cost are kept for 35 days, so a period that starts earlier shows none."),
  ).toBeVisible();
  await expect(page.getByRole("columnheader")).toHaveCount(5);
});

test("teams and cost tags are groups, and a tag stays in the address", async ({ page }) => {
  await stubApi(page);
  await page.goto("/w/acme/usage");
  const by = page.getByLabel("Group by");
  await by.selectOption("team");
  await expect(page).toHaveURL(/\/usage\?by=team$/);
  await expect(page.getByRole("region", { name: "Usage by Team" })).toContainText("No team");
  const asked = page.waitForRequest((r) => r.url().includes("group_by=tag"));
  await by.selectOption({ label: "Tag cost_center" });
  expect(new URL((await asked).url()).searchParams.get("group_by")).toBe("tag:cost_center");
  await expect(page.getByRole("region", { name: "Usage by Tag cost_center" })).toContainText("No value");
  await page.reload();
  await expect(by.locator("option:checked")).toHaveText("Tag cost_center");
});

test("a period too old for teams is not asked for, and another group brings the figures back", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.goto("/w/acme/usage?period=last&by=team");
  await expect(page.getByRole("heading", { name: "This period is too old to group by Team" })).toBeVisible();
  await stubs.settled();
  expect(stubs.sent.filter((s) => s.path.endsWith("/usage"))).toHaveLength(0);
  await page.getByLabel("Group by").selectOption("person");
  await expect(page.getByRole("region", { name: "Usage by Person" })).toBeVisible();
});

test("a failed read says why", async ({ page }) => {
  await stubApi(page, {
    [READ]: { status: 400, json: { error: { code: "invalid_argument", message: "The range is too long." } } },
  });
  await page.goto("/w/acme/usage");
  await expect(page.getByRole("alert")).toContainText("The range is too long.");
});

test("the chart shows core hours for each day, read with the arrow keys or as a table", async ({ page }) => {
  await stubApi(page);
  await page.goto("/w/acme/usage");
  const chart = page.getByRole("region", { name: "Core hours per day" });
  const plot = chart.getByRole("group");
  // 31 days, one of them with no query: a day of nothing has no column.
  await expect(plot.locator("path.bar")).toHaveCount(30);
  const spoken = plot.locator("[aria-live]");
  await expect(spoken).toHaveText("");
  // By keyboard the last day is read at once.
  await page.getByRole("combobox", { name: "Figure", exact: true }).focus();
  while (!(await plot.evaluate((e) => e === document.activeElement))) await page.keyboard.press("Tab");
  await expect(spoken).toHaveText(/28.*: 176$/);
  await expect(plot.locator(".db-tip")).toContainText("176");
  await page.keyboard.press("ArrowLeft");
  await expect(spoken).toHaveText(/27.*: 240$/);
  await page.keyboard.press("Home");
  await expect(spoken).toHaveText(/29.*: 160$/);
  await page.keyboard.press("ArrowLeft");
  await expect(spoken).toHaveText(/29.*: 160$/);
  await page.keyboard.press("Escape");
  await expect(plot.locator(".db-tip")).toHaveCount(0);

  await chart.getByRole("button", { name: "Show as table" }).click();
  const rows = chart.locator("tbody tr");
  await expect(rows).toHaveCount(31);
  await expect(rows.nth(12).getByRole("cell").last()).toHaveText("0");
  await chart.getByRole("button", { name: "Show as chart" }).click();
  await expect(plot).toBeVisible();
});

test("another figure is charted, kept in the address, and an unknown day is not drawn as zero", async ({ page }) => {
  await stubApi(page);
  await page.goto("/w/acme/usage");
  await page.getByRole("combobox", { name: "Figure", exact: true }).selectOption({ label: "Cost" });
  await expect(page).toHaveURL(/\/usage\?measure=cost$/);
  const chart = page.getByRole("region", { name: "Cost per day" });
  await expect(chart.locator("path.bar")).toHaveCount(29);
  await page.reload();
  await chart.getByRole("button", { name: "Show as table" }).click();
  await expect(chart.locator("tbody tr").nth(20).getByRole("cell").last()).toHaveText("Not known");
});

test("the order is kept in the address, and free compute time stays last", async ({ page }) => {
  await stubApi(page);
  await page.goto("/w/acme/usage");
  const table = page.getByRole("region", { name: "Usage by Person" });
  const rows = table.locator("tbody tr");
  await table.getByRole("button", { name: "Cost" }).click();
  await expect(page).toHaveURL(/\/usage\?sort=-cost$/);
  await expect(rows.first()).toContainText("nightly-stats");
  await expect(rows.last()).toContainText("Free compute time");
  await table.getByRole("button", { name: "Cost" }).click();
  await expect(rows.first()).toContainText("Meera Kapoor");
  await expect(rows.last()).toContainText("Free compute time");
  await page.reload();
  await expect(rows.first()).toContainText("Meera Kapoor");
  await page.getByLabel("Period").selectOption("last");
  await expect(page).toHaveURL(/sort=cost/);
  await page.getByLabel("Group by").selectOption("day");
  await expect(page).not.toHaveURL(/sort=/);
});

test("grouped by day, one read serves the chart and the table", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.goto("/w/acme/usage?by=day");
  await expect(page.getByRole("region", { name: "Usage by Day" }).locator("tbody tr")).toHaveCount(30);
  await expect(page.getByRole("region", { name: "Core hours per day" }).locator("path.bar")).toHaveCount(30);
  await stubs.settled();
  expect(stubs.sent.filter((s) => s.path.endsWith("/usage"))).toHaveLength(1);
});

test("on a phone a row is the name and the chosen figure", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 780 });
  await stubApi(page);
  await page.goto("/w/acme/usage?measure=cost");
  const row = page.getByRole("region", { name: "Usage by Person" }).locator("tbody tr").first();
  await expect(row.locator("td:visible")).toHaveCount(2);
  await expect(row).toContainText("167,400");
  expect((await row.boundingBox())?.height).toBeLessThanOrEqual(80);
});

test("usage fits every width, light and dark, with its help open", async ({ page }) => {
  await stubApi(page);
  await page.goto("/w/acme/usage");
  await expect(page.locator("path.bar")).toHaveCount(30);
  await expect(page.getByRole("heading", { level: 1 })).toHaveCount(1);
  await page.getByLabel("About these figures").click();
  await expect(page.getByText("A query counts when it ends.")).toBeVisible();
  await fitsEverywhere(page, page.locator(".k-page"));
});
