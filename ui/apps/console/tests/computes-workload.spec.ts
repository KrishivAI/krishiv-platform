// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// On a compute's page: who is connected now, and the engine's resource groups.
import { expect, test, type Page } from "@playwright/test";
import { COMPUTES, NOW, SESSIONS, stubApi, WORKLOAD } from "./stubs";
import { open } from "./computes-page";

const AT = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m";
const groupRows = (page: Page) => page.getByRole("region", { name: "Resource groups" }).getByRole("row");
const openGroups = (page: Page) => page.getByText("Resource groups", { exact: true }).click();

test("connected now: who, with what and since when; read again every 10 s; End closes one", async ({ page }) => {
  const stubs = await open(page, "/w/acme/computes/etl-m");
  const part = page.getByRole("region", { name: "Connected now" });
  const rows = part.getByRole("listitem");
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(0)).toContainText("nightly-stats");
  await expect(rows.nth(0)).toContainText("Job, running a query");
  await expect(rows.nth(1)).toContainText("PySpark 4.0, idle for 4 min");
  await expect(rows.nth(2)).toContainText("AI agent, idle for 12 min");
  const reads = () => stubs.sent.filter((s) => s.path === `${AT}/sessions`).length;
  const first = reads();
  await page.clock.runFor(10_500);
  await expect.poll(reads).toBeGreaterThan(first);
  await part.getByRole("button", { name: "End the connection of Arjun Rao" }).click();
  await expect
    .poll(() => stubs.sent.some((s) => s.method === "POST" && s.path.endsWith("/sessions/s-2:close")))
    .toBe(true);
});

test("nobody connected says so; an engine that cannot tell shows nothing and is not asked", async ({ page }) => {
  const first = await open(page, "/w/acme/computes/etl-m", { [`GET ${AT}/sessions`]: { json: { items: [] } } });
  await expect(page.getByText("Nobody is connected.")).toBeVisible();
  // Its last read is done: none of it is counted below.
  await first.idle();
  await expect(page.getByRole("heading", { name: "Resource groups" })).toBeVisible();
  const stubs = await open(page, "/w/acme/computes/etl-m", {
    [`GET ${AT}/capabilities`]: {
      json: {
        views: { sessions: { available: false, since: "0.5.0" }, workload: { available: false, since: "0.5.0" } },
      },
    },
  });
  await expect(page.getByRole("heading", { name: "What happened" })).toBeVisible();
  await stubs.idle();
  await expect(page.getByRole("heading", { name: "Connected now" })).toHaveCount(0);
  await expect(page.getByRole("heading", { name: "Resource groups" })).toHaveCount(0);
  expect(stubs.sent.some((s) => s.path.endsWith("/workload"))).toBe(false);
});

test("workload: read once opened; groups under their parents, limits, a count at its limit, hidden counters", async ({
  page,
}) => {
  const stubs = await open(page, "/w/acme/computes/etl-m");
  await expect(page.getByRole("heading", { name: "Resource groups" })).toBeVisible();
  await stubs.idle();
  expect(stubs.sent.some((s) => s.path === `${AT}/workload`)).toBe(false);
  await openGroups(page);
  const rows = groupRows(page);
  await expect(rows).toHaveCount(4);
  const cell = (row: number, nth: number) => rows.nth(row).getByRole("cell").nth(nth);
  await expect(cell(1, 0)).toHaveText("root batch. Fair, weight 1");
  await expect(cell(1, 1)).toHaveText("—");
  await expect(cell(1, 3)).toHaveText("—");
  await expect(cell(2, 0)).toHaveText("etl etl. Fair, weight 3");
  await expect(cell(2, 1)).toHaveText("1 / 1 at the limit");
  await expect(cell(2, 3)).toHaveText("6 GiB / 32 GiB 16 GiB per query");
  await expect(cell(3, 0)).toContainText("By priority, 5");
  await expect(cell(3, 2)).toHaveText("0 / 0 at the limit");
  await expect(cell(3, 3)).toContainText("12 GiB / 100 GiB scanned until");
  const reads = () =>
    stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m/workload").length;
  const first = reads();
  await page.clock.runFor(10_500);
  await expect.poll(reads).toBeGreaterThan(first);
});

test("workload: no groups, or a compute that just stopped, says there are none", async ({ page }) => {
  const stopped = {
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
  };
  for (const answer of [{ json: { items: [] } }, stopped]) {
    await open(page, "/w/acme/computes/etl-m", { [`GET ${AT}/workload`]: answer });
    await openGroups(page);
    await expect(page.getByText("It has no resource groups now.")).toBeVisible();
    await expect(page.getByRole("alert")).toHaveCount(0);
  }
});

test("workload: a starting compute is not asked", async ({ page }) => {
  const stubs = await open(page, "/w/acme/computes/etl-m", {
    [`GET ${AT}`]: { json: { ...COMPUTES.items[0], state: "starting" } },
  });
  await expect(page.getByRole("heading", { name: "What happened" })).toBeVisible();
  await stubs.idle();
  expect(stubs.sent.some((s) => /\/(workload|sessions)$/.test(s.path))).toBe(false);
});

async function paged(page: Page, part: string, pages: Record<string, { status?: number; json: unknown }[]>) {
  const tokens: string[] = [];
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page);
  await page.route(`**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m/${part}?*`, async (route) => {
    const token = new URL(route.request().url()).searchParams.get("page_token") ?? "";
    const nth = tokens.filter((t) => t === token).length;
    tokens.push(token);
    const answers = pages[token] ?? [];
    await route.fulfill(answers[Math.min(nth, answers.length - 1)] ?? { status: 500, json: {} });
  });
  await page.goto(`/w/acme/computes/etl-m`);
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

test("sessions of two pages: every one is listed", async ({ page }) => {
  const late = { ...SESSIONS.items[0]!, id: "s-9" };
  const tokens = await paged(page, "sessions", {
    "": [{ json: { items: SESSIONS.items, next_page_token: "p2" } }],
    p2: [{ json: { items: [late] } }],
  });
  const n = SESSIONS.items.length + 1;
  await expect(page.getByRole("region", { name: "Connected now" }).getByRole("listitem")).toHaveCount(n);
  expect(tokens.slice(0, 2)).toEqual(["", "p2"]);
});

test("workload of two pages shows every group; a stale page token reads again from the first page", async ({
  page,
}) => {
  const late = { ...WORKLOAD.items.at(-1)!, group_id: "root.late" };
  const tokens = await paged(page, "workload", {
    "": [
      { json: { items: [WORKLOAD.items[0]], next_page_token: "old" } },
      { json: { items: WORKLOAD.items, next_page_token: "new" } },
    ],
    old: [STALE],
    new: [{ json: { items: [late] } }],
  });
  await openGroups(page);
  const rows = groupRows(page);
  await expect(rows).toHaveCount(WORKLOAD.items.length + 2);
  await expect(rows.last().getByRole("cell").first()).toContainText("late");
  expect(tokens.slice(0, 4)).toEqual(["", "old", "", "new"]);
});

test("workload: a page token stale a second time is an error, not a third read", async ({ page }) => {
  const tokens = await paged(page, "workload", {
    "": [{ json: { items: WORKLOAD.items, next_page_token: "old" } }],
    old: [STALE],
  });
  await openGroups(page);
  await expect(page.getByText("The page token is no longer valid.")).toBeVisible();
  expect(tokens).toEqual(["", "old", "", "old"]);
});
