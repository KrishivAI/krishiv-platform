// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Usage page: the month against its budget or as its own sum, who and what used it, the month and the grouping in the
// address, what is missing from the hours, whose use a member sees, the file, and its empty and failed states.
import { readFile } from "node:fs/promises";
import { expect, test, type Page } from "@playwright/test";
import { arrowsOf } from "./arrows";
import { ERROR } from "./auth-helpers";
import { BUDGET_STATUS, BUDGETS, CAPABILITIES, COMPUTES, NOW, stubApi, USAGE, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const READ = `GET ${API}/usage`;
const RIGHTS = `GET ${API}/me/capabilities`;
const NO_BUDGETS: Overrides = { [`GET ${API}/budgets`]: { json: { items: [] } } };

test.beforeEach(async ({ page }) => {
  await page.clock.setFixedTime(NOW);
});

async function open(page: Page, overrides: Overrides = {}, search = "") {
  const stubs = await stubApi(page, overrides);
  await page.goto(`/w/acme/usage${search}`);
  await expect(page.getByRole("heading", { level: 1, name: "Usage" })).toBeVisible();
  await stubs.settled();
  return stubs;
}
const usedBy = (page: Page) => page.getByRole("list", { name: "Used by" }).getByRole("listitem");
const group = (page: Page) => page.getByRole("combobox", { name: "Used by" });

test("this month by person, against the budget of everything", async ({ page }) => {
  const stubs = await open(page);
  const read = stubs.sent.find((s) => s.path === `${API}/usage`);
  expect(Object.fromEntries(new URL(read!.request.url()).searchParams)).toEqual({
    group_by: "person",
    from: "2026-11-01T00:00:00.000Z",
    to: "2026-11-28T17:41:00.000Z",
  });
  await expect(page.getByText("5,880 of 12,000 core hours in November")).toBeVisible();
  await expect(page.getByRole("progressbar", { name: "49 percent used" })).toBeVisible();
  await expect(page.getByText("Cost 825,000, at today's rates")).toBeVisible();
  const rows = usedBy(page);
  await expect(rows).toHaveCount(4);
  await expect(rows.nth(0)).toContainText("nightly-stats");
  await expect(rows.nth(0)).toContainText("Service account");
  await expect(rows.nth(0)).toContainText("3,428.0 h");
  await expect(rows.nth(1)).toContainText("Asha Rao");
  await expect(rows.nth(3), "free time comes last").toContainText("Compute time without queries");
  await expect(page.getByText("Only your own use")).toHaveCount(0);
});

test("without a budget of everything the month is its own sum", async ({ page }) => {
  await open(page, NO_BUDGETS);
  await expect(page.getByText("6,600.0 core hours in November")).toBeVisible();
  await expect(page.getByRole("progressbar")).toHaveCount(0);
});

test("budgets that cannot be read leave the month and its rows", async ({ page }) => {
  await open(page, { [`GET ${API}/budgets`]: { status: 400, json: ERROR("invalid_request") } });
  await expect(page.getByText("6,600.0 core hours in November")).toBeVisible();
  await expect(usedBy(page)).toHaveCount(4);
  await expect(page.getByRole("region", { name: "Budgets" }).getByRole("alert")).toBeVisible();
});

test("a month whose budget cannot be worked out is its own sum", async ({ page }) => {
  await open(page, {
    [`GET ${API}/budgets/bud_all/status`]: { json: { ...BUDGET_STATUS[3], state: "incomplete", spent: null } },
  });
  await expect(page.getByText("6,600.0 core hours in November")).toBeVisible();
});

test("a used-up budget fills the bar and says how much", async ({ page }) => {
  await open(page, {
    [`GET ${API}/budgets/bud_all/status`]: { json: { ...BUDGET_STATUS[3], spent: 12_400, forecast: 13_300 } },
  });
  await expect(page.getByText("12,400 of 12,000 core hours in November")).toBeVisible();
  await expect(page.getByRole("progressbar", { name: "103 percent used" })).toBeVisible();
});

test("last month and another group are read again and kept in the address", async ({ page }) => {
  await open(page);
  expect(await arrowsOf(group(page))).toBe(1);
  await group(page).selectOption({ label: "job" });
  await expect(page).toHaveURL(/\/usage\?by=job$/);
  await expect(usedBy(page).last()).toContainText("Not from a job");
  const asked = page.waitForRequest((r) => r.url().includes("from=2026-10-01"));
  await page.getByRole("button", { name: "Show last month" }).click();
  expect(new URL((await asked).url()).searchParams.get("to")).toBe("2026-11-01T00:00:00.000Z");
  await expect(page).toHaveURL(/\/usage\?period=last&by=job$/);
  await expect(page.getByText("core hours in October")).toBeVisible();
  await page.getByRole("button", { name: "Show this month" }).click();
  await expect(page).toHaveURL(/\/usage\?by=job$/);
});

test("teams and cost tags are groups, and a tag stays in the address", async ({ page }) => {
  await open(page);
  await group(page).selectOption({ label: "team" });
  await expect(page).toHaveURL(/\/usage\?by=team$/);
  await expect(page.getByRole("list", { name: "Used by" })).toContainText("No team");
  const asked = page.waitForRequest((r) => r.url().includes("group_by=tag"));
  await group(page).selectOption({ label: "tag cost_center" });
  expect(new URL((await asked).url()).searchParams.get("group_by")).toBe("tag:cost_center");
  await expect(page.getByRole("list", { name: "Used by" })).toContainText("No value");
  await page.reload();
  await expect(group(page).locator("option:checked")).toHaveText("tag cost_center");
});

test("last month is too old for teams: it is not asked for, and people still show", async ({ page }) => {
  const stubs = await open(page, {}, "?period=last&by=team");
  await expect(page.getByRole("heading", { name: "Last month is too old for this list" })).toBeVisible();
  expect(stubs.sent.filter((s) => s.request.url().includes("group_by=team"))).toHaveLength(0);
  await group(page).selectOption({ label: "person" });
  await expect(usedBy(page)).toHaveCount(4);
});

test("a member sees only their own use, and is told so", async ({ page }) => {
  await open(page, { ...NO_BUDGETS, [READ]: { json: { ...USAGE, scope: "own" } } });
  await expect(page.getByText("Only your own use", { exact: true })).toBeVisible();
});

test("a cut answer says so, and the rows come fifty at a time", async ({ page }) => {
  const groups = Array.from({ length: 60 }, (_, i) => ({
    ...USAGE.totals,
    kind: "value",
    queries: 100 - i,
    person: `usr_${i}`,
    person_name: `Person ${i}`,
  }));
  await open(page, { [READ]: { json: { ...USAGE, groups, truncated: true } } });
  await expect(usedBy(page)).toHaveCount(50);
  await expect(page.getByText("Only 60 rows are listed, and not always the largest.")).toBeVisible();
  await page.getByRole("button", { name: "Show more" }).click();
  await expect(usedBy(page)).toHaveCount(60);
  await expect(page.getByRole("button", { name: "Show more" })).toHaveCount(0);
});

test("nothing used yet", async ({ page }) => {
  const totals = { queries: 0, wall_ns: 0, cpu_ns: 0, bytes_scanned: 0 };
  await open(page, { ...NO_BUDGETS, [READ]: { json: { ...USAGE, totals, groups: [] } } });
  await expect(page.getByRole("heading", { name: "Nothing used in November" })).toBeVisible();
  await expect(page.getByRole("list", { name: "Used by" })).toHaveCount(0);
});

test("what is missing from the hours is named, and nothing is said when nothing is", async ({ page }) => {
  const overrides: Overrides = {
    [READ]: {
      json: {
        ...USAGE,
        cores_missing_sizes: ["XXL"],
        cost_missing_sizes: ["L", "XL"],
        reported_by_computes: [
          { id: "cmp-7", name: "corp-spark", queries: 12, cpu_ns: 4e12 },
          { id: "cmp-8", name: "lab", queries: 1, cpu_ns: 1e9 },
        ],
      },
    },
  };
  await open(page, overrides);
  await expect(page.locator(".note")).toHaveText([
    "Some core hours are missing, because the cores of these sizes are not known: XXL.",
    "Some cost is missing, because these sizes have no rate: L and XL.",
    /in no total: corp-spark \(12 queries\) and lab \(1 query\)\.$/,
  ]);
  overrides[READ] = { json: { ...USAGE, cores_missing_sizes: [], cost_missing_sizes: [] } };
  await page.reload();
  await expect(usedBy(page)).toHaveCount(4);
  await expect(page.locator(".note")).toHaveCount(0);
});

test("a compute that is not metered says so in place of its hours", async ({ page }) => {
  const own = { ...USAGE.totals, kind: "value", compute: "cmp_own", compute_name: "on-prem" };
  const groups = [
    { ...own, compute_hours: undefined, core_hours: undefined, cost: undefined },
    // Deleted: its name may be another compute's by now.
    { ...own, compute: "cmp_gone", compute_name: "etl-m" },
  ];
  const listed = { ...COMPUTES, items: [...COMPUTES.items, { ...COMPUTES.items[0], id: "cmp_own", name: "on-prem" }] };
  const json = { ...USAGE, group_by: ["compute"], groups, not_metered_computes: [{ id: "cmp_own", name: "on-prem" }] };
  await open(page, { [READ]: { json }, [`GET ${API}/computes`]: { json: listed } }, "?by=compute");
  await expect(usedBy(page).filter({ hasText: "on-prem" })).toContainText("Not metered");
  await expect(page.getByText("Not metered, so in no total here: on-prem.")).toBeVisible();
  // The server finds a compute by its name only.
  await expect(page.getByRole("link", { name: "on-prem" })).toHaveAttribute("href", "/w/acme/computes/on-prem");
  await expect(usedBy(page).filter({ hasText: "etl-m" })).toBeVisible();
  await expect(usedBy(page).getByRole("link", { name: "etl-m" })).toHaveCount(0);
});

test("a month whose hours are gone shows its queries, and says why", async ({ page }) => {
  const bare = { queries: 4, wall_ns: 1e9, cpu_ns: 1e9, bytes_scanned: 1024 };
  const groups = [{ ...bare, kind: "value", person: "usr_asha", person_name: "Asha Rao" }];
  await open(page, { [READ]: { json: { ...USAGE, basis: "queries", totals: bare, groups } } }, "?period=last");
  await expect(page.getByText("4 queries in October")).toBeVisible();
  await expect(usedBy(page).first()).toContainText("4 queries");
  await expect(page.getByText("Core hours are kept for 35 days, so this period shows queries only.")).toBeVisible();
});

test("a failed read says why, once", async ({ page }) => {
  await open(page, {
    ...NO_BUDGETS,
    [READ]: { status: 400, json: { error: { code: "invalid_argument", message: "The range is too long." } } },
  });
  await expect(page.getByRole("alert")).toHaveCount(1);
  await expect(page.getByRole("alert")).toContainText("The range is too long.");
});

test("a person's name leads to their access only for someone who may open it", async ({ page }) => {
  const overrides: Overrides = { [RIGHTS]: { json: { ...CAPABILITIES, pages: [...CAPABILITIES.pages, "access"] } } };
  await open(page, overrides);
  await expect(page.getByRole("link", { name: "Asha Rao" })).toHaveAttribute("href", "/w/acme/access/usr_asha");
  overrides[RIGHTS] = { json: { ...CAPABILITIES, pages: CAPABILITIES.pages.filter((id) => id !== "access") } };
  await page.reload();
  await expect(usedBy(page).nth(1)).toContainText("Asha Rao");
  await expect(page.getByRole("link", { name: "Asha Rao" })).toHaveCount(0);
});

test("the file has every row and figure in plain numbers; a phone has no button for it", async ({ page }) => {
  await open(page);
  const button = page.getByRole("button", { name: "Download CSV" });
  const saved = page.waitForEvent("download");
  await button.click();
  const file = await saved;
  expect(file.suggestedFilename()).toBe("usage-acme-person-2026-10-29-2026-11-28.csv");
  const lines = (await readFile(await file.path(), "utf8")).split("\r\n");
  // The heading, the four rows and the end of the last line.
  expect(lines).toHaveLength(6);
  expect(lines[0]).toMatch(/^\uFEFFPerson,/);
  expect(lines).toContain("Asha Rao,usr_asha,15000,301320,908000,1319413953331,83.7,1339.2,167400");
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(button).toBeHidden();
});

test("the budgets stand under the use, those that need a look in their own words", async ({ page }) => {
  await open(page);
  const rows = page.getByRole("list", { name: "Budgets" }).getByRole("listitem");
  await expect(rows).toHaveCount(BUDGETS.items.length);
  await expect(rows.filter({ hasText: "etl-m cost" })).toContainText("no rate for the sizes M");
  await expect(rows.filter({ hasText: "Nightly project" })).toContainText("Its tag is no longer in use");
  await expect(rows.filter({ hasText: "Team data-eng" })).toContainText("Used up: 2,140 of 2,000 core hours");
  const all = rows.filter({ hasText: "Everything" });
  await expect(all).toContainText("12,000 core hours a month");
  await expect(all).toContainText("5,880 core hours used");
  await all.getByRole("link").press("Enter");
  await expect(page).toHaveURL(/\/usage\/budgets\/bud_all$/);
});

test("usage and its help fit every width, light and dark", async ({ page }) => {
  await open(page);
  await page.getByRole("button", { name: "Help: Usage" }).click();
  // The help lies over the page, so each is checked by itself.
  const panel = page.getByRole("dialog", { name: "Help: Usage" });
  await expect(panel).toContainText("A query counts when it ends.");
  await fitsEverywhere(page, panel);
  await page.keyboard.press("Escape");
  await expect(panel).toBeHidden();
  await fitsEverywhere(page, page.locator(".k-page"));
});
