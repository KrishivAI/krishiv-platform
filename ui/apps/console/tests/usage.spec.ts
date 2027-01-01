// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Usage page: what it asks for, whose queries it says it counts, the grouping (teams and cost tags too), the hours
// and cost with what is missing from them, the month against its budgets, what grew most in a week, the search and the
// file, and its empty and failed states.
import { readFile } from "node:fs/promises";
import AxeBuilder from "@axe-core/playwright";
import { expect, test } from "@playwright/test";
import { arrowsOf } from "./arrows";
import { BUDGET_STATUS, BUDGETS, CAPABILITIES, COMPUTES, FORECAST, NOW, stubApi, USAGE, USAGE_DAYS } from "./stubs";
import { fitsEverywhere } from "./widths";

const READ = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/usage";
const API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const RIGHTS = `GET ${API}/me/capabilities`;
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
  expect(await arrowsOf(page.getByLabel("Group by"))).toBe(1);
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
  // The expected cost is the month's, whatever period is chosen.
  await expect(page.getByText("Expected cost this month: about 825,000", { exact: true })).toBeVisible();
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
    "Share of the highest Core hours",
  ]);
  const idle = table.locator("tbody tr").last();
  await expect(idle).toContainText("Free compute time");
  await expect(idle).toContainText("Computes ran with no query on them");
  await expect(idle.getByRole("cell", { name: "229,000", exact: true })).toBeVisible();
  await expect(idle.getByRole("progressbar"), "free time has no share").toHaveCount(0);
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
  await expect(row.getByRole("cell", { name: "—", exact: true })).toHaveCount(1);
  await expect(page.getByText("Some cost is missing, because these sizes have no rate: L and XL.")).toBeVisible();
  await expect(page.getByText("The last hours of this period can still change.")).toHaveCount(0);
});

test("an admin reads what the month is expected to cost, and from how many days", async ({ page }) => {
  await stubApi(page);
  await page.goto("/w/acme/usage");
  await expect(page.getByText("Expected cost this month: about 825,000", { exact: true })).toBeVisible();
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
  await expect(page.getByText("because these sizes have no rate: L and XL.")).toBeVisible();

  await stubApi(page, { [FORECAST_READ]: { json: { ...none, reason: "month_too_young" } } });
  const answered = page.waitForResponse((r) => r.url().endsWith("/usage/forecast"));
  await page.reload();
  await answered;
  await expect(page.getByRole("region", { name: "Usage by Person" })).toBeVisible();
  await expect(page.getByText(/expected cost/i)).toHaveCount(0);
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
  const groups = [
    { ...own, compute_hours: undefined, core_hours: undefined, cost: undefined },
    // Deleted: its name may be another compute's by now.
    { ...own, compute: "cmp_gone", compute_name: "etl-m" },
  ];
  const json = { ...USAGE, group_by: ["compute"], groups, not_metered_computes: [{ id: "cmp_own", name: "on-prem" }] };
  const listed = { ...COMPUTES, items: [...COMPUTES.items, { ...COMPUTES.items[0], id: "cmp_own", name: "on-prem" }] };
  await stubApi(page, { [READ]: { json }, [`GET ${API}/computes`]: { json: listed } });
  await page.goto("/w/acme/usage?by=compute");
  const row = page.getByRole("row", { name: /on-prem/ });
  // The server finds a compute by its name only.
  await expect(row.getByRole("link", { name: "on-prem" })).toHaveAttribute("href", "/w/acme/computes/on-prem");
  const deleted = page.getByRole("row", { name: /etl-m/ });
  await expect(deleted).toBeVisible();
  await expect(deleted.getByRole("link")).toHaveCount(0);
  await expect(row.getByText("Not metered", { exact: true })).toBeVisible();
  await expect(row.getByRole("cell", { name: "—", exact: true })).toHaveCount(2);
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
  await expect(page.getByRole("columnheader")).toHaveCount(6);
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
  const byTeam = (s: { request: { url: () => string } }) => s.request.url().includes("group_by=team");
  expect(stubs.sent.filter(byTeam)).toHaveLength(0);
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

test("what computes reported themselves is named apart, in no total", async ({ page }) => {
  await stubApi(page, {
    [READ]: {
      json: {
        ...USAGE,
        reported_by_computes: [
          { id: "cmp-7", name: "corp-spark", queries: 12, cpu_ns: 4e12 },
          { id: "cmp-8", name: "lab", queries: 1, cpu_ns: 1e9 },
        ],
      },
    },
  });
  await page.goto("/w/acme/usage");
  await expect(
    page.getByText("in no total here: corp-spark (12 queries) and lab (1 query).", { exact: false }),
  ).toBeVisible();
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
  expect(stubs.sent.filter((s) => s.request.url().includes("group_by=day"))).toHaveLength(1);
});

test("on a phone a row is the name and the chosen figure", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 780 });
  await stubApi(page);
  await page.goto("/w/acme/usage?measure=cost");
  const row = page.getByRole("region", { name: "Usage by Person" }).locator("tbody tr").first();
  await expect(row.locator("td:visible")).toHaveCount(2);
  await expect(row).toContainText("167,400");
  expect((await row.boundingBox())?.height).toBeLessThanOrEqual(80);
  // The headers are not drawn, but a screen reader still has their names, and the keyboard finds no button there.
  const head = page.getByRole("region", { name: "Usage by Person" }).locator("thead");
  await expect(head.getByRole("columnheader", { name: "Person" })).toHaveCount(1);
  await expect(head.locator("button")).toHaveCount(0);
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
});

test("this month is shown against the workspace's budget, with the budgets that need a look", async ({ page }) => {
  await stubApi(page);
  // The month is this one, whatever period the page shows.
  await page.goto("/w/acme/usage?period=last");
  await expect(page.locator(".us-month dd")).toHaveText([/^5,880\b/, /^6,310\b/, /^12,000\b/]);
  const warnings = page.locator(".us-warn li");
  await expect(warnings).toHaveText([
    /^Team data-eng has passed its budget: 2,140\b.* of 2,000\b/,
    /^Nightly project will pass its budget on about .*30.*: 932\b.* of 900\b/,
  ]);
  await expect(page.locator(".us-warn").getByRole("link", { name: "Open budgets" })).toHaveAttribute(
    "href",
    "/w/acme/usage/budgets",
  );
});

test("a workspace with no budget has a line that leads to one, and no warning", async ({ page }) => {
  await stubApi(page, { [`GET ${API}/budgets`]: { json: { items: [] } } });
  await page.goto("/w/acme/usage");
  const line = page.getByText("This workspace has no budget for the month.");
  await expect(line.getByRole("link", { name: "Open budgets" })).toHaveAttribute("href", "/w/acme/usage/budgets");
  await expect(page.locator(".us-month, .us-warn")).toHaveCount(0);
});

test("a month whose cost is not whole is not shown as a figure", async ({ page }) => {
  const whole = BUDGETS.items.filter((b) => b.id === "bud_all");
  const status = { ...BUDGET_STATUS.find((b) => b.budget_id === "bud_all"), state: "incomplete" };
  await stubApi(page, {
    [`GET ${API}/budgets`]: { json: { items: whole } },
    [`GET ${API}/budgets/bud_all/status`]: { json: status },
  });
  await page.goto("/w/acme/usage");
  await expect(page.locator(".us-month dd")).toHaveText(["Not known", "Not known", /^12,000\b/]);
});

test("one budget whose month cannot be read says so, and the others still show", async ({ page }) => {
  const other = BUDGETS.items.find((b) => b.id !== "bud_all")!;
  const stubs = await stubApi(page, {
    [`GET ${API}/budgets/${other.id}/status`]: {
      status: 400,
      json: { error: { code: "invalid_argument", message: "No status now." } },
    },
  });
  await page.goto("/w/acme/usage");
  await stubs.idle();
  await expect(page.getByRole("alert")).toContainText("No status now.");
  await expect(page.locator(".us-month dd")).toHaveText([/\d/, /\d/, /^12,000\b/]);
});

test("budgets that cannot be read say so, and the usage below still shows", async ({ page }) => {
  await stubApi(page, {
    [`GET ${API}/budgets`]: { status: 400, json: { error: { code: "invalid_argument", message: "No budgets now." } } },
  });
  await page.goto("/w/acme/usage");
  await expect(page.getByRole("alert")).toContainText("No budgets now.");
  await expect(page.getByRole("region", { name: "Usage by Person" }).locator("tbody tr")).toHaveCount(4);
});

/** The last seven whole days as `USAGE`; in the seven before them nightly-stats cost 300,000 less. */
const weekly = (q: URLSearchParams) => {
  if (q.get("group_by") === "day") return USAGE_DAYS;
  if (q.get("from") !== "2026-11-14T00:00:00.000Z") return USAGE;
  const groups = USAGE.groups.map((g) => (g.person === "sp_nightly" ? { ...g, cost: g.cost - 300_000 } : g));
  return { ...USAGE, groups, totals: { ...USAGE.totals, cost: USAGE.totals.cost - 300_000 } };
};

test("what grew most in a week is named, with a way to it", async ({ page }) => {
  const stubs = await stubApi(page, { [READ]: { json: weekly } });
  await page.goto("/w/acme/usage");
  const driver = page.locator(".us-driver");
  await expect(driver).toContainText(
    "nightly-stats cost 300,000 more in the last 7 full days than in the 7 days before.",
  );
  await expect(driver.getByRole("link", { name: "Open nightly-stats" })).toHaveAttribute(
    "href",
    "/w/acme/access/sp_nightly",
  );
  const asked = stubs.sent.map((s) => new URL(s.request.url()).searchParams);
  const week = (from: string) => asked.find((q) => q.get("from") === from)?.get("to");
  expect(week("2026-11-21T00:00:00.000Z")).toBe("2026-11-28T00:00:00.000Z");
  expect(week("2026-11-14T00:00:00.000Z")).toBe("2026-11-21T00:00:00.000Z");
});

test("two weeks alike name nothing", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.goto("/w/acme/usage");
  await stubs.idle();
  await expect(page.locator(".us-driver")).toHaveCount(0);
});

test("a person's name leads to their access, for someone who may open Access", async ({ page }) => {
  await stubApi(page);
  await page.goto("/w/acme/usage");
  const table = page.getByRole("region", { name: "Usage by Person" });
  await expect(table.getByRole("link", { name: "Asha Rao" })).toHaveAttribute("href", "/w/acme/access/usr_asha");
  await expect(table.getByRole("link")).toHaveCount(3);
});

test("without the Access page a person's name is no link", async ({ page }) => {
  const pages = CAPABILITIES.pages.filter((p) => p !== "access");
  const stubs = await stubApi(page, { [RIGHTS]: { json: { ...CAPABILITIES, pages } } });
  await page.goto("/w/acme/usage");
  const table = page.getByRole("region", { name: "Usage by Person" });
  await expect(table).toContainText("Asha Rao");
  await stubs.idle();
  await expect(table.getByRole("link")).toHaveCount(0);
});

test("a person whose name is not known is no link", async ({ page }) => {
  const groups = USAGE.groups.map((g, i) => (i === 0 ? { ...g, person: "usr_gone", person_name: null } : g));
  await stubApi(page, { [READ]: { json: { ...USAGE, groups } } });
  await page.goto("/w/acme/usage");
  const table = page.getByRole("region", { name: "Usage by Person" });
  const row = table.getByRole("row", { name: /Unknown person/ });
  await expect(row).toContainText("usr_gone");
  await expect(table.getByRole("link").first(), "the others stay links").toBeVisible();
  await expect(row.getByRole("link")).toHaveCount(0);
});

test("without a cost on the page nothing says that some is missing", async ({ page }) => {
  const bare = <T extends object>(g: T) => ({ ...g, cost: undefined });
  const json = { ...USAGE, totals: bare(USAGE.totals), groups: USAGE.groups.map(bare), cost_missing_sizes: ["XS"] };
  await stubApi(page, { [READ]: { json } });
  await page.goto("/w/acme/usage");
  await expect(page.getByRole("region", { name: "Usage by Person" })).toContainText("nightly-stats");
  await expect(page.getByRole("columnheader", { name: "Cost" })).toHaveCount(0);
  await expect(page.getByText("Some cost is missing")).toHaveCount(0);
});

test("a month that has used less than 1 core hour does not say 0", async ({ page }) => {
  const status = { ...BUDGET_STATUS.find((b) => b.budget_id === "bud_all"), spent: 0 };
  await stubApi(page, { [`GET ${API}/budgets/bud_all/status`]: { json: status } });
  await page.goto("/w/acme/usage");
  await expect(page.locator(".us-month dd").first()).toHaveText("Less than 1 core hour");
});

test("each row's share is of the highest row, in the chosen figure", async ({ page }) => {
  await stubApi(page);
  await page.goto("/w/acme/usage?measure=cost");
  const table = page.getByRole("region", { name: "Usage by Person" });
  await expect(table.getByRole("progressbar")).toHaveCount(3);
  await expect(table.getByRole("progressbar", { name: "nightly-stats: 100% of the highest Cost" })).toBeVisible();
  await expect(table.getByRole("progressbar", { name: "Asha Rao: 39% of the highest Cost" })).toBeVisible();
});

test("the search narrows the rows, and the file has every row in plain numbers", async ({ page }) => {
  await stubApi(page);
  await page.goto("/w/acme/usage");
  const rows = page.getByRole("region", { name: "Usage by Person" }).locator("tbody tr");
  const box = page.getByRole("searchbox", { name: "Search by name" });
  await box.fill("asha");
  await expect(rows).toHaveCount(1);
  const saved = page.waitForEvent("download");
  await page.getByRole("button", { name: "Download", exact: true }).click();
  const file = await saved;
  expect(file.suggestedFilename()).toBe("usage-acme-person-2026-10-29-2026-11-28.csv");
  const lines = (await readFile(await file.path(), "utf8")).split("\r\n");
  // The heading, the four rows and the end of the last line.
  expect(lines).toHaveLength(6);
  expect(lines[0]).toMatch(/^\uFEFFPerson,/);
  expect(lines).toContain("Asha Rao,usr_asha,15000,301320,908000,1319413953331,83.7,1339.2,167400");
  await box.fill("nobody at all");
  await expect(rows.filter({ hasText: "Asha Rao" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Download", exact: true })).toBeEnabled();
  await box.fill("");
  await expect(rows).toHaveCount(4);
});

test("usage and its help fit every width, light and dark", async ({ page }) => {
  await stubApi(page, { [READ]: { json: weekly } });
  await page.goto("/w/acme/usage");
  await expect(page.locator("path.bar")).toHaveCount(30);
  await expect(page.locator(".us-driver")).toBeVisible();
  await expect(page.locator(".us-warn li")).toHaveCount(2);
  await expect(page.getByRole("heading", { level: 1 })).toHaveCount(1);
  await page.getByRole("button", { name: "Help: Usage" }).click();
  await expect(page.getByText("A query counts when it ends.")).toBeVisible();
  // The help lies over the page, so each is checked by itself.
  const panel = page.getByRole("dialog", { name: "Help: Usage" });
  await fitsEverywhere(page, panel);
  await page.keyboard.press("Escape");
  await expect(panel).toBeHidden();
  await fitsEverywhere(page, page.locator(".k-page"));
});
