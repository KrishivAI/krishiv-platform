// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Queries page: whose queries it lists, its filters, its pages and its failed reads.
import { expect, test } from "@playwright/test";
import { CAPABILITIES, ME, NOW, QUERIES, queryList, queryRow, stubApi } from "./stubs";
import { open, listCalls } from "./queries-page";

const MONITOR = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: { ...CAPABILITIES, monitor: ["etl-m"] } },
};

test("my queries first: the live block on top, a failure names its error class", async ({ page }) => {
  const stubs = await open(page, "/w/acme/queries");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Queries");
  // No Monitor: no Person filter, and every read asks for the caller's own id.
  await expect(page.getByLabel("Person")).toHaveCount(0);
  await expect(page.getByRole("heading", { name: "Running and queued" })).toContainText("1");
  const live = page.getByRole("listitem").filter({ hasText: "percentile" });
  await expect(live).toContainText("Waiting to start");
  // The record names its compute by id; the page names it from the computes list. A live row's source is what
  // the server knows of it while it runs.
  await expect(live).toContainText("Asha Rao, Other, on etl-m");

  const grid = page.getByRole("region", { name: "List of finished queries", exact: true });
  const failed = grid.getByRole("row").filter({ hasText: "device_stats" });
  await expect(failed.getByRole("cell").first()).toHaveText("Failed");
  await expect(failed).toContainText("TABLE_OR_VIEW_NOT_FOUND");
  // Priya's queries are not mine.
  await expect(grid).not.toContainText("DIVIDE_BY_ZERO");
  await expect(grid.getByRole("row")).toHaveCount(5);
  await expect(page.getByText(/^Times in UTC[+-]\d\d:\d\d$/)).toBeVisible();

  // The live block asks for each live state (without one the server adds ended rows of all time); the ended list
  // asks for both phases in its window and keeps the ended ones.
  const calls = listCalls(stubs);
  expect(calls.map((p) => p.get("person"))).toEqual(calls.map(() => ME.id));
  const liveCalls = calls.filter((p) => p.get("page_size") === "200");
  expect(liveCalls.map((p) => p.get("status")).sort()).toEqual(["queued", "running"]);
  for (const p of liveCalls) expect(queryList(p).items.every((r) => r.phase === "live")).toBe(true);
  const finished = calls.filter((p) => p.get("page_size") === "50");
  expect(finished.map((p) => p.get("status"))).toEqual([null]);
  expect(finished[0]?.get("from")).toBe(new Date(Date.parse(NOW) - 86_400_000).toISOString());
});

test("with Monitor: everyone's, the running one with its time; Cancel only on my own statement's", async ({ page }) => {
  const stubs = await open(page, "/w/acme/queries", MONITOR);
  await page.getByRole("button", { name: "Help: Queries" }).click();
  await expect(page.getByText("You see your own queries, and everyone's on computes you can monitor.")).toBeVisible();
  await page.keyboard.press("Escape");
  await page.getByLabel("Person").selectOption("everyone");
  await expect(page).toHaveURL(/\/w\/acme\/queries\?person=everyone$/);
  await expect(page.getByRole("heading", { name: "Running and queued" })).toContainText("2");
  const running = page.getByRole("listitem").filter({ hasText: "daily_device_stats" });
  await expect(running).toContainText("Priya Shah, Job run, on etl-m");
  await expect(running).toContainText("elapsed");
  // Priya's has no cancel route; mine runs through my console statement.
  await expect(running.getByRole("button", { name: /^Cancel/ })).toHaveCount(0);
  await expect(page.getByRole("button", { name: /^Cancel/ })).toHaveCount(1);
  // "everyone" sends no person: the server lists what the caller may see.
  await expect.poll(() => listCalls(stubs).some((p) => !p.has("person"))).toBe(true);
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
  await expect(page.getByRole("heading", { name: "Running and queued" })).toHaveCount(0);
  expect(listCalls(stubs)).toEqual([]);
});

test("a query that ends on its own leaves the live block and enters the finished list", async ({ page }) => {
  await open(page, "/w/acme/queries");
  const grid = page.getByRole("region", { name: "List of finished queries", exact: true });
  await expect(page.getByRole("heading", { name: "Running and queued" })).toContainText("1");
  await expect(grid).not.toContainText("percentile");
  // From now on the server holds it as ended: no longer live, now in history.
  const wait = QUERIES.find((r) => r.query_id === "q_wait1");
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries?*", async (route) => {
    const list = queryList(new URL(route.request().url()).searchParams);
    const rest = list.items.filter((r) => r.query_id !== "q_wait1");
    const ended = wait ? [{ ...wait, phase: "history", state: "finished", ended_at: NOW }] : [];
    await route.fulfill({ json: { items: [...rest, ...ended] } });
  });
  await expect(page.getByRole("heading", { name: "Running and queued" })).toContainText("0", { timeout: 15_000 });
  await expect(grid.getByRole("row").filter({ hasText: "percentile" })).toBeVisible();
});

test("ended queries stay reachable behind pages of live ones", async ({ page }) => {
  // 260 live queries submitted in the window come first in a list without a status: five pages of 50 hold no ended
  // row, so the first read passes over four of them and the page reads on by itself.
  const busy = Array.from({ length: 260 }, (_, i) =>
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
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries?*", (route) => {
    const params = new URL(route.request().url()).searchParams;
    reads.push(params);
    return route.fulfill({ json: queryList(params, [...busy, ...QUERIES]) });
  });
  await page.goto("/w/acme/queries");
  await stubs.settled();
  // The live block's running read holds its page of 200.
  await expect(page.getByRole("heading", { name: "Running and queued" })).toContainText("201");
  const ended = () => reads.filter((p) => p.get("page_size") === "50");
  const grid = page.getByRole("region", { name: "List of finished queries", exact: true });
  await expect(grid.getByRole("row").filter({ hasText: "device_stats" })).toBeVisible();
  expect(ended().map((p) => p.get("page_token"))).toEqual([null, "o50", "o100", "o150", "o200", "o250"]);
  await expect(page.getByRole("heading", { name: "No queries yet" })).toHaveCount(0);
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

test("a record's link is its engine id", async ({ page }) => {
  await open(page, "/w/acme/queries");
  const grid = page.getByRole("region", { name: "List of finished queries", exact: true });
  await expect(grid.getByRole("link", { name: /device_stats/ })).toHaveAttribute("href", "/w/acme/queries/q_fail1");
});

test("the Source filter finds what the agent ran", async ({ page }) => {
  const stubs = await open(page, "/w/acme/queries");
  await page.getByLabel("Source").selectOption("agent");
  await page.getByLabel("Time").selectOption("1h");
  await expect(page).toHaveURL(/\?source=agent&time=1h$/);
  const grid = page.getByRole("region", { name: "List of finished queries", exact: true });
  await expect(grid.getByRole("row")).toHaveCount(2);
  await expect(grid).toContainText("Agent MCP");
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

test("the Recorded by filter finds what computes reported, marked and without Run again", async ({ page }) => {
  const stubs = await open(page, "/w/acme/queries", {
    ...MONITOR,
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries": { json: { items: [REPORTED] } },
  });
  await page.getByLabel("Recorded by").selectOption({ label: "The compute itself" });
  await expect.poll(() => listCalls(stubs).some((p) => p.get("reported_by") === "compute")).toBe(true);
  // Such a query has no person the platform knows.
  await expect(page.getByLabel("Person")).toBeDisabled();
  const grid = page.getByRole("region", { name: "List of finished queries", exact: true });
  await expect(grid).toContainText("Reported by the compute");
  await expect(grid.getByRole("button", { name: /Run again/ })).toHaveCount(0);
});

test("an address with filters opens the same list", async ({ page }) => {
  const stubs = await open(page, "/w/acme/queries?person=everyone&status=failed&compute=etl-m", MONITOR);
  await expect(page.getByLabel("Person")).toHaveValue("everyone");
  await expect(page.getByLabel("Status")).toHaveValue("failed");
  await expect(page.getByRole("combobox", { name: /^Compute/ })).toHaveValue("etl-m");
  // A finished status: no live block.
  await expect(page.getByRole("heading", { name: "Running and queued" })).toHaveCount(0);
  const grid = page.getByRole("region", { name: "List of finished queries", exact: true });
  await expect(grid.getByRole("row")).toHaveCount(2);
  await expect(grid).toContainText("DIVIDE_BY_ZERO");
  const calls = listCalls(stubs);
  expect(calls).toHaveLength(1);
  expect(calls[0]?.get("status")).toBe("failed");
  // The compute by its id; the person is read only after the capabilities: never a first read as "me".
  expect(calls[0]?.get("compute")).toBe("cmp-1");
  expect(calls.every((p) => !p.has("person"))).toBe(true);
});

test("a person's name leads to their page in Access, for a viewer who may open it", async ({ page }) => {
  await open(page, "/w/acme/queries?person=everyone", MONITOR);
  const grid = page.getByRole("region", { name: "List of finished queries", exact: true });
  await expect(grid.getByRole("link", { name: "Priya Shah" }).first()).toHaveAttribute(
    "href",
    /^\/w\/acme\/access\/[^/]+$/,
  );
  await open(page, "/w/acme/queries/q_7f3a91");
  await expect(page.getByRole("main").getByRole("link", { name: "Asha Rao" })).toHaveAttribute(
    "href",
    /^\/w\/acme\/access\/[^/]+$/,
  );
});

test("without Access a person's name is plain text", async ({ page }) => {
  const caps = { ...CAPABILITIES, monitor: ["etl-m"], pages: CAPABILITIES.pages.filter((p) => p !== "access") };
  const noAccess = { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: caps } };
  await open(page, "/w/acme/queries?person=everyone", noAccess);
  const grid = page.getByRole("region", { name: "List of finished queries", exact: true });
  await expect(grid).toContainText("Priya Shah");
  await expect(grid.getByRole("link", { name: "Priya Shah" })).toHaveCount(0);
  await open(page, "/w/acme/queries/q_7f3a91", noAccess);
  await expect(page.getByRole("main")).toContainText("Asha Rao");
  await expect(page.getByRole("main").getByRole("link", { name: "Asha Rao" })).toHaveCount(0);
});

test("everyone in an address without Monitor reads as me", async ({ page }) => {
  const stubs = await open(page, "/w/acme/queries?person=everyone");
  await expect(page.getByRole("region", { name: "List of finished queries", exact: true })).not.toContainText(
    "DIVIDE_BY_ZERO",
  );
  expect(listCalls(stubs).every((p) => p.get("person") === ME.id)).toBe(true);
});

test("no match offers to clear the filters", async ({ page }) => {
  await open(page, "/w/acme/queries?status=finished&source=notebook");
  await expect(page.getByRole("heading", { name: "No match" })).toBeVisible();
  await page.getByRole("button", { name: "Clear filters" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/queries$/);
  await expect(
    page.getByRole("region", { name: "List of finished queries", exact: true }).getByRole("row"),
  ).toHaveCount(5);
});

test.describe("on a phone", () => {
  test.use({ viewport: { width: 390, height: 844 } });

  test("did my nightly query finish: the status is the first thing in its card", async ({ page }) => {
    await open(page, "/w/acme/queries");
    const card = page.getByRole("region", { name: "List of finished queries", exact: true }).getByRole("row").filter({
      hasText: "Which devices reported late",
    });
    await expect(card.getByRole("cell").first()).toHaveText("Succeeded");
    await expect(card.getByRole("cell").first()).toBeInViewport();
  });
});
