// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The tab Queries of Activity: whose queries it lists, the filters a link brings, its pages and its failed reads.
import { expect, test, type Page } from "@playwright/test";
import { CAPABILITIES, ME, NOW, QUERIES, queryList, queryRow, stubApi } from "./stubs";
import { open, listCalls } from "./queries-page";

const MONITOR = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: { ...CAPABILITIES, monitor: ["etl-m"] } },
};

const now = (page: Page) => page.getByRole("region", { name: "Running now", exact: true });
const today = (page: Page) => page.getByRole("region", { name: "Today", exact: true });
const rows = (page: Page) => page.locator("li.k-item");
const LIST = "**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries?*";
const wait = QUERIES.find((r) => r.query_id === "q_wait1");

test("my queries: what runs now on top, then the last 30 days by day", async ({ page }) => {
  const stubs = await open(page, "/w/acme/queries");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Activity");
  await expect(now(page).getByRole("listitem")).toHaveCount(1);
  await expect(now(page)).toContainText("percentile");
  await expect(now(page)).toContainText("You, waits to start");
  await expect(rows(page).filter({ hasText: "device_stats" })).toContainText("You, failed after");
  // Priya's queries are not mine.
  await expect(page.locator(".k-page")).not.toContainText("Priya Shah");

  // What runs is asked for by each live state (without one the server adds ended rows of all time); the ended list asks
  // for both phases in its window and keeps the ended ones.
  const calls = listCalls(stubs);
  expect(calls.map((p) => p.get("person"))).toEqual(calls.map(() => ME.id));
  const liveCalls = calls.filter((p) => p.get("page_size") === "200");
  expect(liveCalls.map((p) => p.get("status")).sort()).toEqual(["queued", "running"]);
  const finished = calls.filter((p) => p.get("page_size") === "50");
  expect(finished.map((p) => p.get("status"))).toEqual([null]);
  expect(finished[0]?.get("from")).toBe(new Date(Date.parse(NOW) - 30 * 86_400_000).toISOString());
});

test("with Monitor: everyone's, each with who ran it and where", async ({ page }) => {
  const stubs = await open(page, "/w/acme/queries", MONITOR);
  await expect(now(page).getByRole("listitem")).toHaveCount(2);
  await expect(now(page)).toContainText("Priya Shah, in a job");
  // "everyone" sends no person: the server lists what the caller may see.
  const calls = listCalls(stubs);
  expect(calls.length).toBeGreaterThan(0);
  expect(calls.every((p) => !p.has("person"))).toBe(true);
});

test("with Monitor, a link to one's own queries reads only those, until the filter is taken off", async ({ page }) => {
  const stubs = await open(page, "/w/acme/queries?person=me", MONITOR);
  await expect(now(page).getByRole("listitem")).toHaveCount(1);
  expect(listCalls(stubs).every((p) => p.get("person") === ME.id)).toBe(true);
  await page.getByRole("button", { name: "Remove the filter: Only mine" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/queries$/);
  await expect(now(page).getByRole("listitem")).toHaveCount(2);
});

test("a failed capabilities read is a failed page with a retry, not a skeleton for ever", async ({ page }) => {
  const stubs = await open(page, "/w/acme/queries", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
      status: 500,
      json: { error: { code: "internal", message: "down", support_id: "cap-500" } },
    },
  });
  // The page's own failed state (the frame may say so too), with no loading skeleton left behind.
  const body = page.locator(".k-page");
  await expect(body.getByRole("button", { name: "Try again" })).toBeVisible({ timeout: 15_000 });
  await expect(body.locator(".k-loading")).toHaveCount(0);
  await expect(page.getByRole("heading", { name: "Running now" })).toHaveCount(0);
  expect(listCalls(stubs)).toEqual([]);
});

test("a query that ends on its own moves from what runs now to its day", async ({ page }) => {
  await open(page, "/w/acme/queries");
  await expect(now(page)).toContainText("percentile");
  // From now on the server holds it as ended: no longer live, now in history.
  await page.route(LIST, async (route) => {
    const list = queryList(new URL(route.request().url()).searchParams);
    const rest = list.items.filter((r) => r.query_id !== "q_wait1");
    const ended = wait ? [{ ...wait, phase: "history", state: "finished", ended_at: NOW }] : [];
    await route.fulfill({ json: { items: [...ended, ...rest] } });
  });
  await expect(today(page)).toContainText("percentile", { timeout: 15_000 });
  await expect(now(page)).toHaveCount(0);
});

test("ended queries stay reachable behind pages of live ones", async ({ page }) => {
  // 160 live queries submitted in the window come first in a list without a status: three pages of 50 hold no ended
  // row, so the page reads on by itself.
  const busy = Array.from({ length: 160 }, (_, i) =>
    queryRow({
      query_id: `q_busy${i}`,
      state: "running",
      statement_text: `SELECT ${i}`,
      submitted_at: "2026-11-28T17:00:00Z",
    }),
  );
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page);
  const reads: URLSearchParams[] = [];
  await page.route(LIST, (route) => {
    const params = new URL(route.request().url()).searchParams;
    reads.push(params);
    return route.fulfill({ json: queryList(params, [...busy, ...QUERIES]) });
  });
  await page.goto("/w/acme/queries");
  await stubs.settled();
  await expect(rows(page).filter({ hasText: "device_stats" })).toBeVisible();
  const ended = reads.filter((p) => p.get("page_size") === "50").map((p) => p.get("page_token"));
  expect(ended).toEqual([null, "o50", "o100", "o150"]);
  await expect(page.getByRole("heading", { name: "No queries in the last 30 days" })).toHaveCount(0);
});

test("Show more reads the older queries", async ({ page }) => {
  const old = Array.from({ length: 70 }, (_, i) =>
    queryRow({
      query_id: `q_old${i}`,
      state: "finished",
      statement_text: `SELECT ${i} AS old`,
      submitted_at: new Date(Date.parse(NOW) - (i + 1) * 60_000).toISOString(),
      ended_at: new Date(Date.parse(NOW) - (i + 1) * 60_000 + 1000).toISOString(),
    }),
  );
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page);
  await page.route(LIST, (route) =>
    route.fulfill({ json: queryList(new URL(route.request().url()).searchParams, old) }),
  );
  await page.goto("/w/acme/queries");
  await stubs.settled();
  await expect(rows(page)).toHaveCount(50);
  const more = page.getByRole("button", { name: "Show more" });
  await more.click();
  await expect(rows(page)).toHaveCount(70);
  await expect(more).toHaveCount(0);
});

test("a failed read of who I am is a failed page with a retry", async ({ page }) => {
  const stubs = await open(page, "/w/acme/queries", {
    "GET /api/v1/me": {
      status: 500,
      json: { error: { code: "internal", message: "down", support_id: "me-500" } },
    },
  });
  await expect(page.locator(".k-page").getByRole("button", { name: "Try again" })).toBeVisible({ timeout: 15_000 });
  await expect(page.locator(".k-page .k-loading")).toHaveCount(0);
  expect(listCalls(stubs)).toEqual([]);
});

test("a link's filters are asked of the server and shown, each with a way to take it off", async ({ page }) => {
  const stubs = await open(page, "/w/acme/queries?status=failed&compute=etl-m", MONITOR);
  // A finished status: nothing that runs is read.
  await expect(now(page)).toHaveCount(0);
  await expect(rows(page)).toHaveCount(1);
  const calls = listCalls(stubs);
  expect(calls).toHaveLength(1);
  expect(calls[0]?.get("status")).toBe("failed");
  // The compute by its id; the person is read only after the capabilities: never a first read as "me".
  expect(calls[0]?.get("compute")).toBe("cmp-1");
  expect(calls[0]?.has("person")).toBe(false);
  await page.getByRole("button", { name: "Remove the filter: etl-m" }).click();
  await expect(page).toHaveURL(/\?status=failed$/);
  await expect(rows(page)).toHaveCount(2);
});

test("a link to what the agent ran shows only that", async ({ page }) => {
  const stubs = await open(page, "/w/acme/queries?source=agent&time=1h");
  await expect(rows(page)).toHaveCount(1);
  await expect(rows(page)).toContainText("MCP, AI agent");
  expect(listCalls(stubs).some((p) => p.get("source") === "agent")).toBe(true);
});

/** A query a registered compute told of itself; the person cannot manage that compute, so its text is not sent. */
const REPORTED = queryRow({
  query_id: "q_reported",
  state: "cancelled",
  statement_text: null,
  submitted_at: "2026-11-28T16:00:00Z",
  ended_at: "2026-11-28T16:00:02Z",
  reported_by: "compute",
  statement_hidden: true,
});

test("a query whose text is hidden says so, and offers no way to open it", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  const stubs = await open(page, "/w/acme/queries?reported=compute", {
    ...MONITOR,
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries": { json: { items: [REPORTED] } },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_reported": { json: REPORTED },
  });
  await expect.poll(() => listCalls(stubs).some((p) => p.get("reported_by") === "compute")).toBe(true);
  await expect(page.getByRole("button", { name: "Remove the filter: Reported by the compute" })).toBeVisible();
  await rows(page).getByRole("button").click();
  const side = page.getByRole("complementary", { name: "Query" });
  await expect(side).toContainText("You may not read the text of this query.");
  await expect(side.getByRole("button", { name: "Open in SQL" })).toHaveCount(0);
});

test("a person's name on a query's page leads to their page in Access, for a viewer who may open it", async ({
  page,
}) => {
  const name = page.getByRole("main").getByRole("link", { name: "Asha Rao" });
  await open(page, "/w/acme/queries/q_7f3a91");
  await expect(name).toHaveAttribute("href", /^\/w\/acme\/access\/[^/]+$/);
  const caps = { ...CAPABILITIES, monitor: ["etl-m"], pages: CAPABILITIES.pages.filter((p) => p !== "access") };
  await open(page, "/w/acme/queries/q_7f3a91", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: caps },
  });
  await expect(page.getByRole("main")).toContainText("Asha Rao");
  await expect(name).toHaveCount(0);
});

test("everyone in an address without Monitor reads as me", async ({ page }) => {
  const stubs = await open(page, "/w/acme/queries?person=everyone");
  await expect(rows(page).first()).toBeVisible();
  await expect(page.locator(".k-page")).not.toContainText("Priya Shah");
  expect(listCalls(stubs).every((p) => p.get("person") === ME.id)).toBe(true);
});

test("no match offers to show all", async ({ page }) => {
  await open(page, "/w/acme/queries?status=finished&source=notebook");
  await expect(page.getByRole("heading", { name: "Nothing found" })).toBeVisible();
  await page.getByRole("button", { name: "Show all" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/queries$/);
  await expect(now(page).getByRole("listitem")).toHaveCount(1);
});

test("without any query the page says when one shows", async ({ page }) => {
  await open(page, "/w/acme/queries", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries": { json: { items: [], next_page_token: null } },
  });
  await expect(page.getByRole("heading", { name: "No queries in the last 30 days" })).toBeVisible();
});
