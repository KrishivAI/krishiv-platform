// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The workspace's Monitoring page: what it shows of each part, that it reads again by itself, and that a check that
// cannot be read is never shown as zeros or as healthy.
import { expect, test, type Page } from "@playwright/test";
import { CAPABILITIES, FAILURE_CAUSES, HEALTH, MONITORING_OVERRIDES, NOW, stubApi, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const WS = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const READ = `GET ${WS}/health`;

async function open(page: Page, overrides: Overrides = {}) {
  await page.clock.install({ time: new Date(NOW) });
  const all: Overrides = { ...MONITORING_OVERRIDES, ...overrides };
  const stubs = await stubApi(page, all);
  // The heading shows before any health figures: wait for the first health answer so the tests that count reads or
  // replace the answer start from a page that has its figures.
  const health = page.waitForResponse((r) => new URL(r.url()).pathname === `${WS}/health`);
  await page.goto("/w/acme/monitoring");
  await health;
  await stubs.settled();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Activity");
  await expect(page.locator(".ac-tabs [aria-current=page]")).toHaveText("Health");
  const reads = () => stubs.sent.filter((s) => s.path === `${WS}/health`).length;
  return { stubs, all, reads };
}

const part = (page: Page, name: string) => page.getByRole("region", { name, exact: true });
const stat = (page: Page, name: string, label: string) =>
  part(page, name)
    .locator("dl > div")
    .filter({ has: page.getByText(label, { exact: true }) })
    .locator("dd");

test("each part has its state, its reason, its counts and the way to look closer", async ({ page }) => {
  await open(page);
  const head = page.locator(".hl-line");
  await expect(head.locator(".k-badge")).toHaveText("Needs attention");
  await expect(head.getByRole("status")).toHaveText("Something needs attention.");
  await expect(head).toContainText(/Checked at \d/);
  const computes = part(page, "Computes");
  await expect(computes).toContainText("Needs attention");
  await expect(computes).toContainText("1 compute has failed or cannot be reached.");
  await expect(stat(page, "Computes", "Running")).toHaveText("2");
  await expect(stat(page, "Computes", "Failed")).toHaveText("1");
  await expect(computes.getByRole("link", { name: "Open Computes" })).toHaveAttribute("href", "/w/acme/computes");

  const queries = part(page, "Queries");
  await expect(queries).toContainText("Last 24 hours");
  await expect(stat(page, "Queries", "Finished")).toHaveText("1,842");
  await expect(stat(page, "Queries", "Queue wait, 95th percentile")).toHaveText("840 ms");
  await expect(queries.getByRole("listitem")).toHaveCount(3);
  await expect(queries.getByRole("listitem").first()).toContainText("TABLE_OR_VIEW_NOT_FOUND");
  await expect(queries.getByRole("listitem").first()).toContainText("14 times");
  await queries.getByRole("link", { name: "Open failed queries" }).click();
  await expect(page).toHaveURL("/w/acme/queries?person=everyone&status=failed");
});

test("a reader without Monitor is led to their own failed queries, and the link says so", async ({ page }) => {
  await open(page, {
    [`GET ${WS}/me/capabilities`]: {
      json: { ...CAPABILITIES, pages: [...CAPABILITIES.pages, "monitoring"], monitor: [] },
    },
  });
  await part(page, "Queries").getByRole("link", { name: "Open my failed queries" }).click();
  await expect(page).toHaveURL("/w/acme/queries?status=failed");
});

test("a compute that stops shows within a minute, without a press", async ({ page }) => {
  const { all, reads } = await open(page);
  expect(reads()).toBe(1);
  all[READ] = {
    json: {
      state: "failing",
      checked_at: "2026-11-28T17:41:40Z",
      parts: [{ part: "computes", state: "failing", reason: "compute_failed", counts: { failed: 2, running: 0 } }],
    },
  };
  await page.clock.runFor(31_000);
  await expect(page.locator(".hl-overall")).toContainText("Something has failed.");
  await expect(part(page, "Computes")).toContainText("2 computes have failed or cannot be reached.");
  await expect(part(page, "Queries")).toHaveCount(0);
});

test("a part that could not be read says so and shows no number", async ({ page }) => {
  await open(page, {
    [READ]: {
      json: {
        ...HEALTH,
        state: "ok",
        parts: [
          { ...HEALTH.parts[0], state: "ok", reason: null },
          { part: "queries", state: "unavailable", reason: "timeout", window: "PT24H" },
        ],
      },
    },
  });
  await expect(page.locator(".hl-overall")).toContainText("Not every part could be read.");
  const queries = part(page, "Queries");
  await expect(queries).toContainText("Could not be read");
  await expect(queries).toContainText("The check did not end in time.");
  await expect(queries.locator("dl")).toHaveCount(0);
});

test("a part, a count and a reason this console does not know are shown by name", async ({ page }) => {
  await open(page, {
    [READ]: {
      json: {
        ...HEALTH,
        parts: [{ part: "alerts", state: "attention", reason: "not_installed", counts: { firing: 3 } }],
      },
    },
  });
  await expect(part(page, "alerts")).toContainText("Reason: not_installed");
  await expect(stat(page, "alerts", "firing")).toHaveText("3");
});

test("a workspace where no query ran says so", async ({ page }) => {
  await open(page, {
    [READ]: {
      json: {
        ...HEALTH,
        state: "ok",
        parts: [{ part: "queries", state: "ok", window: "PT24H", counts: { finished: 0, failed: 0 } }],
      },
    },
  });
  await expect(part(page, "Queries")).toContainText("No query ended in this window.");
});

for (const [width, panels, numbers] of [
  [360, 1, 2],
  [1024, 2, 3],
  [1440, 2, 3],
] as const)
  test(`at ${width} px the panels and their numbers use the width`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    await open(page);
    // How many boxes stand on the first one's line.
    const inFirstRow = async (selector: string) => {
      const tops = await page.locator(selector).evaluateAll((all) => all.map((e) => e.getBoundingClientRect().top));
      return tops.filter((top) => Math.abs(top - (tops[0] ?? 0)) < 2).length;
    };
    await expect(part(page, "Queries")).toBeVisible();
    expect(await inFirstRow(".hl-part")).toBe(panels);
    expect(await inFirstRow("[aria-labelledby=part-queries] dl > div")).toBeGreaterThanOrEqual(numbers);
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
  });

const refused = { status: 503, json: { error: { code: "unavailable", message: "refused", support_id: "stub-1" } } };

test("a later check that fails keeps the figures and says they may be old", async ({ page }) => {
  const { all } = await open(page);
  all[READ] = refused;
  await page.clock.runFor(60_000);
  await expect(page.getByText("these figures may be old")).toBeVisible();
  await expect(stat(page, "Computes", "Running")).toHaveText("2");
  delete all[READ];
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(page.getByText("these figures may be old")).toHaveCount(0);
});

test("a first read that fails shows the refusal and no state", async ({ page }) => {
  const { all } = await open(page, { [READ]: { ...refused, status: 403 } });
  await expect(page.locator(".hl-overall")).toHaveCount(0);
  await expect(page.getByText("stub-1")).toBeVisible();
  delete all[READ];
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(part(page, "Computes")).toBeVisible();
});

test("the menu has the entry only when the capability report names it", async ({ page }) => {
  const entry = page.getByRole("navigation").getByRole("link", { name: "Monitoring" });
  const { stubs, all } = await open(page);
  await expect(entry).toHaveAttribute("aria-current", "page");
  all[`GET ${WS}/me/capabilities`] = { json: CAPABILITIES };
  // `settled()` still holds the first load's answers, and the menu is empty while the report is read: wait for the
  // reloaded report so the absence below is the report's doing.
  const report = page.waitForResponse((r) => new URL(r.url()).pathname === `${WS}/me/capabilities`);
  await page.reload();
  await report;
  await stubs.settled();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Activity");
  await expect(page.locator(".ac-tabs [aria-current=page]")).toHaveText("Health");
  await expect(entry).toHaveCount(0);
});

const CAUSES = `GET ${WS}/failure-causes`;
const week = (page: Page, days: string) => part(page, "Failures by cause").getByRole("row").filter({ hasText: days });

test("failures by cause: a row for each week with its share, its causes and what no rule explains", async ({
  page,
}) => {
  await open(page);
  const causes = part(page, "Failures by cause");
  await expect(causes.getByRole("row")).toHaveCount(5);
  const now = week(page, "This week so far");
  await expect(now).toContainText(/Nov 23\s–\s29, 2026/u);
  // 118 of the 129 diagnosed ones: the two not diagnosed yet are not part of the share.
  await expect(now.getByRole("cell")).toHaveText([/Nov 23/u, "131", "118", "11", "2", "91%", /Object not found: 61/u]);
  await expect(now).toContainText("Error in the query: 38");
  await expect(now).toContainText("Other causes: 7");
  await expect(now).not.toContainText("Time limit");
  await expect(week(page, "Only part of this week is kept")).toContainText("100%");
  await expect(week(page, "Nov 9").getByRole("cell").nth(5)).toHaveText("None");
  await expect(causes.getByRole("listitem")).toHaveCount(2);
  await expect(causes.getByRole("listitem").first()).toContainText("KRISHIV_SHUFFLE_FETCH_FAILED");
  await expect(causes.getByRole("listitem").first()).toContainText("96 times");
  await expect(causes).toContainText("Query history is kept for 21 days");
});

test("failure causes that cannot be read leave the health figures, and are read again on a press", async ({ page }) => {
  const { all } = await open(page, {
    [CAUSES]: { status: 503, json: { error: { code: "UNAVAILABLE", message: "" } } },
  });
  const causes = part(page, "Failures by cause");
  await expect(causes.getByRole("alert")).toBeVisible();
  await expect(causes.getByRole("table")).toHaveCount(0);
  await expect(stat(page, "Queries", "Finished")).toHaveText("1,842");
  delete all[CAUSES];
  await causes.getByRole("button", { name: "Try again" }).click();
  await expect(causes.getByRole("table")).toBeVisible();
  await expect(causes.getByRole("alert")).toHaveCount(0);
});

test("weeks without a failed query say so instead of showing a table of zeros", async ({ page }) => {
  await open(page, {
    [CAUSES]: {
      json: {
        checked_at: "2026-11-28T17:40:56Z",
        weeks: FAILURE_CAUSES.weeks.map((w) => ({
          ...w,
          failures: 0,
          explained: 0,
          unexplained: 0,
          undiagnosed: 0,
          causes: [],
        })),
        unexplained_classes: [],
      },
    },
  });
  const causes = part(page, "Failures by cause");
  await expect(causes).toContainText("No query failed in these weeks.");
  await expect(causes.getByRole("table")).toHaveCount(0);
  await expect(causes).not.toContainText("Query history is kept");
});

test("failures by cause fit every screen size, light and dark", async ({ page }) => {
  test.slow();
  await open(page);
  await fitsEverywhere(page, part(page, "Failures by cause"));
});
