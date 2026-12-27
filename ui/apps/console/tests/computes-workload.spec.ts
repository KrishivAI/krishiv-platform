// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A compute's Workload and Sessions tabs.
import { expect, test, type Page } from "@playwright/test";
import { COMPUTES, NOW, SESSIONS, stubApi, WORKLOAD } from "./stubs";
import { notYet, open, tabOf } from "./computes-page";

test("workload: a starting compute reads nothing; a 409 from a compute that just stopped reads as stopped", async ({
  page,
}) => {
  notYet("workload");
  const starting = { ...COMPUTES.items[0], state: "starting" };
  const stubs = await open(page, "/w/acme/computes/etl-m?tab=workload", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m": { json: starting },
  });
  await expect(page.getByText("Shown while it runs; it is Starting now.")).toBeVisible();
  expect(stubs.sent.some((s) => s.path.endsWith("/workload"))).toBe(false);
  await open(page, "/w/acme/computes/etl-m?tab=workload", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m/workload": {
      status: 409,
      json: {
        error: {
          code: "KRISHIV_COMPUTE_NOT_RUNNING",
          class: "conflict",
          message: "The compute is not running.",
          parameters: { state: "stopped" },
          support_id: "4bf92f35",
        },
      },
    },
  });
  await expect(page.getByText("It is stopped, so no queries are admitted.")).toBeVisible();
});

test("sessions poll every 10 s while visible, and End closes one", async ({ page }) => {
  notYet("sessions");
  const stubs = await open(page, "/w/acme/computes/etl-m?tab=sessions");
  const grid = page.getByRole("region", { name: "Sessions" });
  await expect(grid.getByRole("row")).toHaveCount(4);
  await expect(grid.getByRole("row").nth(1)).toContainText("nightly-stats (job)");
  await expect(grid.getByRole("row").nth(2)).toContainText("4 min");
  const reads = () =>
    stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m/sessions").length;
  const first = reads();
  await page.clock.runFor(10_500);
  await expect.poll(reads).toBeGreaterThan(first);
  await grid.getByRole("button", { name: "End the session of Arjun Rao" }).click();
  await expect
    .poll(() => stubs.sent.some((s) => s.method === "POST" && s.path.endsWith("/sessions/s-2:close")))
    .toBe(true);
});

test("workload: groups under their parents, limits, a count at its limit, hidden counters", async ({ page }) => {
  notYet("workload");
  const stubs = await open(page, "/w/acme/computes/etl-m?tab=workload");
  const grid = page.getByRole("region", { name: "Resource groups" });
  const rows = grid.getByRole("row");
  await expect(rows).toHaveCount(4);
  await expect(rows.nth(1).getByRole("cell").nth(0)).toHaveText("root");
  await expect(rows.nth(1).getByRole("cell").nth(3)).toHaveText("—");
  await expect(rows.nth(1).getByRole("cell").nth(5)).toHaveText("—");
  await expect(rows.nth(2).getByRole("cell").nth(0)).toHaveText("etl");
  await expect(rows.nth(2).getByRole("cell").nth(2)).toHaveText("Fair, weight 3");
  await expect(rows.nth(2).getByRole("cell").nth(3)).toHaveText("1 / 1 at the limit");
  await expect(rows.nth(2).getByRole("cell").nth(5)).toHaveText("6 GiB / 32 GiB");
  await expect(rows.nth(3).getByRole("cell").nth(2)).toHaveText("By priority, 5");
  await expect(rows.nth(3).getByRole("cell").nth(4)).toHaveText("0 / 0 at the limit");
  await expect(rows.nth(3).getByRole("cell").nth(7)).toContainText("12 GiB / 100 GiB");
  const reads = () =>
    stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m/workload").length;
  const first = reads();
  await page.clock.runFor(10_500);
  await expect.poll(reads).toBeGreaterThan(first);
});

test("workload: stopped says so without a read; an engine without the view names the version", async ({ page }) => {
  notYet("workload");
  const stubs = await open(page, "/w/acme/computes/bi?tab=workload");
  await expect(page.getByText("It is stopped, so no queries are admitted.")).toBeVisible();
  expect(stubs.sent.some((s) => s.path.endsWith("/workload"))).toBe(false);
  await open(page, "/w/acme/computes/etl-m?tab=workload", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m/capabilities": {
      json: { views: { sessions: { available: true }, workload: { available: false, since: "0.5.0" } } },
    },
  });
  await expect(page.getByText("This compute's engine has no Workload view; engine 0.5.0 adds it.")).toBeVisible();
});

test("workload: no groups configured says every query is admitted as it arrives", async ({ page }) => {
  notYet("workload");
  await open(page, "/w/acme/computes/etl-m?tab=workload", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m/workload": { json: { items: [] } },
  });
  await expect(page.getByRole("heading", { name: "No resource groups" })).toBeVisible();
});

test("a stopped compute has no sessions to show and offers Start", async ({ page }) => {
  notYet("sessions");
  const stubs = await open(page, "/w/acme/computes/bi?tab=sessions");
  await expect(page.getByText("It is stopped, so it has no sessions.")).toBeVisible();
  await expect(page.getByRole("button", { name: "Start" })).toBeVisible();
  expect(stubs.sent.some((s) => s.path.endsWith("/bi/sessions"))).toBe(false);
});

test("an engine too old for the sessions view says which version adds it", async ({ page }) => {
  notYet("sessions");
  await open(page, "/w/acme/computes/etl-m?tab=sessions", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m/capabilities": {
      json: { views: { sessions: { available: false, since: "0.5.0" } } },
    },
  });
  await expect(page.getByText("This compute's engine has no Sessions view; engine 0.5.0 adds it.")).toBeVisible();
  // The Overview has no card for it.
  await tabOf(page, /^Overview/).click();
  await expect(page.getByRole("heading", { name: "Connect" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Sessions" })).toHaveCount(0);
});

async function paged(page: Page, tab: string, pages: Record<string, { status?: number; json: unknown }[]>) {
  const tokens: string[] = [];
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page);
  await page.route(`**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m/${tab}?*`, async (route) => {
    const token = new URL(route.request().url()).searchParams.get("page_token") ?? "";
    const nth = tokens.filter((t) => t === token).length;
    tokens.push(token);
    const answers = pages[token] ?? [];
    await route.fulfill(answers[Math.min(nth, answers.length - 1)] ?? { status: 500, json: {} });
  });
  await page.goto(`/w/acme/computes/etl-m?tab=${tab}`);
  return tokens;
}

/** A cursor whose member no longer takes new sessions. */

const STALE = {
  status: 400,
  json: {
    error: {
      code: "invalid_request",
      message: "The page token is no longer valid.",
      hint: "Start the list again without a page token.",
      details: [{ field: "page_token", problem: "is no longer valid" }],
      support_id: "4bf92f35",
    },
  },
};

test("sessions of two pages: every one is listed and counted", async ({ page }) => {
  notYet("sessions");
  const late = { ...SESSIONS.items[0]!, id: "s-9" };
  const tokens = await paged(page, "sessions", {
    "": [{ json: { items: SESSIONS.items, next_page_token: "p2" } }],
    p2: [{ json: { items: [late] } }],
  });
  const n = SESSIONS.items.length + 1;
  await expect(page.getByRole("region", { name: "Sessions" }).getByRole("row")).toHaveCount(n + 1);
  await expect(tabOf(page, /^Sessions/)).toContainText(String(n));
  expect(tokens.slice(0, 2)).toEqual(["", "p2"]);
});

test("workload of two pages shows every group; a stale page token reads again from the first page", async ({
  page,
}) => {
  notYet("workload");
  const late = { ...WORKLOAD.items.at(-1)!, group_id: "root.late" };
  const tokens = await paged(page, "workload", {
    "": [
      { json: { items: [WORKLOAD.items[0]], next_page_token: "old" } },
      { json: { items: WORKLOAD.items, next_page_token: "new" } },
    ],
    old: [STALE],
    new: [{ json: { items: [late] } }],
  });
  const rows = page.getByRole("region", { name: "Resource groups" }).getByRole("row");
  await expect(rows).toHaveCount(WORKLOAD.items.length + 2);
  await expect(rows.last().getByRole("cell").first()).toHaveText("late");
  expect(tokens.slice(0, 4)).toEqual(["", "old", "", "new"]);
});

test("workload: a page token stale a second time is an error, not a third read", async ({ page }) => {
  notYet("workload");
  const tokens = await paged(page, "workload", {
    "": [{ json: { items: WORKLOAD.items, next_page_token: "old" } }],
    old: [STALE],
  });
  await expect(page.getByText("The page token is no longer valid.")).toBeVisible();
  expect(tokens).toEqual(["", "old", "", "old"]);
});
