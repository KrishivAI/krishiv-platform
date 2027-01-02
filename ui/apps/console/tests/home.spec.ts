// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Home: what needs the person, what to continue, two charts, what runs next and now, each only when it has rows; the
// first day before there is a table; and a person who can open no data.
import { expect, test, type Page } from "@playwright/test";
import { LATE_PAGE } from "./alerts-stubs";
import { DASHBOARDS, DOCUMENT, MINE, SALES, SALES_PAGE, salesPage } from "./dashboards-stubs";
import { BUSY_HOME, FIRST_DAY, INVITED } from "./home-stubs";
import {
  ACCESS_REQUESTS_PAGE,
  CATALOGS,
  COMPUTES,
  fullRun,
  HOME,
  job,
  NOW,
  queryList,
  queryRow,
  stubApi,
  WORKSPACE,
  type Overrides,
} from "./stubs";

type Stubs = Awaited<ReturnType<typeof stubApi>>;

const at = (path: string) => `GET /api/v1/w/${WORKSPACE.id}/${path}`;
const FAILS = { status: 500, json: { error: { code: "internal", message: "x" } } };
const EMPTY = { json: { items: [] } };
const QUIET = { ...HOME, recent: [], failed_runs: [] };
test.beforeEach(async ({ page }) => page.clock.setFixedTime(new Date(NOW)));

const main = (page: Page) => page.getByRole("main");
const rows = (page: Page, name: string) => main(page).getByRole("region", { name }).getByRole("listitem");
const runsOf = (stubs: Stubs) => stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith(":run"));

test("the first day offers a table, the sample data and what comes after, with one main button", async ({ page }) => {
  await stubApi(page, FIRST_DAY);
  await page.goto("/w/acme");
  await expect(main(page).getByRole("heading", { level: 1 })).toHaveText("Home");
  await expect(main(page).getByRole("heading", { name: "There is no data yet" })).toBeVisible();
  await expect(main(page).getByRole("link", { name: "Add data" })).toHaveAttribute(
    "href",
    "/w/acme/catalog/__new-table",
  );
  await expect(main(page).getByRole("button", { name: "Use sample data" })).toBeVisible();
  await expect(main(page).locator(".k-btn--primary")).toHaveCount(1);
  const after = rows(page, "After that").getByRole("link");
  await expect(after).toHaveText(["Write a query", "Put it on a schedule", "Give others access"]);
  for (const name of ["Needs you", "Continue", "Next runs", "Running now"]) {
    await expect(main(page).getByRole("heading", { name })).toHaveCount(0);
  }
  await expect(main(page).getByText("Nothing needs you, and nothing is running.")).toHaveCount(0);
});

test("a person who can open no data and bring none is told whom to ask", async ({ page }) => {
  await stubApi(page, INVITED);
  await page.goto("/w/acme");
  await expect(main(page).getByRole("heading", { name: "You cannot open any data yet" })).toBeVisible();
  await expect(main(page)).toContainText("Ask an admin for the tables you need.");
  await expect(main(page).getByRole("button")).toHaveCount(0);
  await expect(main(page).getByRole("link")).toHaveCount(0);
});

test("what a person without access asked for stays on their Home", async ({ page }) => {
  await stubApi(page, { ...INVITED, ...ACCESS_REQUESTS_PAGE });
  await page.goto("/w/acme");
  await expect(rows(page, "You asked")).toHaveCount(1);
  await expect(rows(page, "You asked")).toContainText("You asked to read churn by region");
});

test("a normal day has what needs the person, two charts of a dashboard, and what runs next", async ({ page }) => {
  const stubs = await stubApi(page, BUSY_HOME);
  await page.goto("/w/acme");
  const needs = rows(page, "Needs you");
  await expect(needs).toHaveCount(4);
  await expect(needs.nth(0)).toContainText("Alert: late_orders");
  await expect(needs.nth(0)).toContainText("1 hour ago. Triggers when the highest value of late is above 100.");
  await expect(needs.nth(0).getByRole("link", { name: "Open: Alert: late_orders" })).toHaveAttribute("href", LATE_PAGE);
  await expect(needs.nth(1).getByRole("link", { name: "Open: daily_device_stats failed" })).toHaveAttribute(
    "href",
    "/w/acme/jobs/job_daily_device_stats/runs/run_daily_device_stats_0",
  );
  // Another person's requests, not this person's own nor one that is decided.
  const decide = main(page).getByRole("link", { name: /^Decide: / });
  await expect(decide).toHaveCount(2);
  await expect(decide.first()).toHaveAttribute("href", "/w/acme/access?tab=requests");
  await expect(needs.filter({ hasText: "asks to read Sales overview" })).toHaveCount(1);

  // Only the two charts run, once; the statements of the other panels do not.
  const charts = main(page).locator(".db-panel");
  await expect(charts).toHaveCount(2);
  await expect(charts.locator("svg").first()).toBeVisible({ timeout: 15_000 });
  await expect(charts.first().getByRole("link").first()).toHaveAttribute("href", SALES_PAGE);
  await stubs.idle();
  expect(runsOf(stubs).map((s) => (s.request.postDataJSON() as { panels: string[] }).panels.length)).toEqual([2]);

  const next = rows(page, "Next runs");
  await expect(next).toHaveCount(2);
  await expect(next.first()).toContainText(/daily_device_stats\s*(today|tomorrow), /);
  // The query that still runs has a part of its own, not a row in both.
  await expect(rows(page, "Continue").filter({ hasText: "percentile" })).toHaveCount(0);
  const running = main(page).getByRole("region", { name: "Running now" });
  await expect(running.getByRole("link", { name: /^SELECT region, percentile/ })).toHaveAttribute(
    "href",
    "/w/acme/queries/q_h1?compute=cmp-2&session=s-1",
  );
  await expect(rows(page, "Continue").getByRole("link", { name: /Which devices reported late/ })).toHaveAttribute(
    "href",
    "/w/acme/queries/q_h3?compute=cmp-2&session=s-1",
  );
  await expect(running.getByRole("link", { name: "All queries" })).toHaveAttribute("href", "/w/acme/queries");
  const reads = stubs.sent.map((s) => new URL(s.request.url()));
  expect(reads.find((u) => u.pathname.endsWith("/alerts"))?.searchParams.get("created_by")).toBe("me");
  expect(reads.find((u) => u.pathname.endsWith("/queries"))?.searchParams.get("person")).toBe("m-1");
});

test("a chart's own statement is no work to continue, also on a later visit, and one that looks like it is", async ({
  page,
}) => {
  const ended = { state: "finished", submitted_at: "2026-11-28T17:20:00Z", ended_at: "2026-11-28T17:20:02Z" };
  // The history keeps a text without its values.
  const like = { ...ended, compute_name: "default", statement_text: "SELECT ? AS n" };
  const chart = queryRow({ ...like, query_id: "q_c1", statement_id: "st-by_day" });
  const own = queryRow({ ...like, query_id: "q_c2", statement_id: "stmt_c2" });
  const other = queryRow({ ...like, query_id: "q_c3", statement_id: "stmt_c3", statement_text: "SELECT mine" });
  let items = [chart, own, other];
  await stubApi(page, {
    ...BUSY_HOME,
    [at("queries")]: { json: (params: URLSearchParams) => queryList(params, items) },
  });
  const continued = rows(page, "Continue");
  const link = (query: string) => continued.locator(`a[href*="/queries/${query}?"]`);
  await page.goto("/w/acme");
  await expect(main(page).locator(".db-panel svg").first()).toBeVisible({ timeout: 15_000 });
  await expect(link("q_c3")).toHaveCount(1);
  await expect(link("q_c2")).toHaveCount(1);
  await expect(link("q_c1")).toHaveCount(0);
  // Its rows are gone since, and with them the statement's id.
  items = [{ ...chart, statement_id: null }, other];
  await page.reload();
  await expect(link("q_c3")).toHaveCount(1);
  await expect(link("q_c1")).toHaveCount(0);
});

test("an alert that looks every minute does not take the place of the person's work", async ({ page }) => {
  const ended = { state: "finished", submitted_at: "2026-11-28T17:20:00Z", ended_at: "2026-11-28T17:20:02Z" };
  const looks = Array.from({ length: 60 }, (_, n) =>
    queryRow({
      ...ended,
      query_id: `q_a${n}`,
      statement_text: "SELECT 1 AS look",
      source: "other",
      // The server keeps a statement for an hour.
      ...(n < 30 && { statement_id: `stmt_a${n}` }),
    }),
  );
  const outside = queryRow({ ...ended, query_id: "q_out", statement_text: "SELECT outside", source: "other" });
  const mine = queryRow({
    ...ended,
    submitted_at: "2026-11-28T09:00:00Z",
    query_id: "q_mine",
    statement_text: "SELECT mine",
  });
  await stubApi(page, {
    ...BUSY_HOME,
    [at("queries")]: { json: (params: URLSearchParams) => queryList(params, [outside, ...looks, mine]) },
  });
  await page.goto("/w/acme");
  await expect(main(page).locator(".db-panel svg").first()).toBeVisible({ timeout: 15_000 });
  const continued = rows(page, "Continue");
  await expect(continued.locator('a[href*="/queries/q_mine?"]')).toHaveCount(1);
  await expect(continued.locator('a[href*="/queries/q_out?"]')).toHaveCount(1);
  await expect(continued.locator('a[href*="/queries/q_a"]')).toHaveCount(0);
});

test("a chart's statement that the history has only after the run is known on a later visit", async ({ page }) => {
  const ended = { state: "finished", submitted_at: "2026-11-28T17:20:00Z", ended_at: "2026-11-28T17:20:02Z" };
  const other = queryRow({ ...ended, query_id: "q_c3", statement_id: "stmt_c3", statement_text: "SELECT mine" });
  const chart = queryRow({ ...ended, query_id: "q_c1", statement_id: "st-by_day", statement_text: "SELECT ? AS n" });
  let items = [other];
  await stubApi(page, {
    ...BUSY_HOME,
    [at("queries")]: { json: (params: URLSearchParams) => queryList(params, items) },
  });
  const link = (query: string) => rows(page, "Continue").locator(`a[href*="/queries/${query}?"]`);
  await page.goto("/w/acme");
  await expect(main(page).locator(".db-panel svg").first()).toBeVisible({ timeout: 15_000 });
  await expect(link("q_c3")).toHaveCount(1);
  items = [chart, other];
  await expect
    .poll(() => page.evaluate(() => localStorage.getItem("krishiv.dashboardRuns")), { timeout: 20_000 })
    .toContain(chart.id);
  items = [{ ...chart, statement_id: null }, other];
  await page.reload();
  await expect(link("q_c3")).toHaveCount(1);
  await expect(link("q_c1")).toHaveCount(0);
});

test("the run each of the person's own failing jobs failed with needs them, the last ended first", async ({ page }) => {
  // The job list has an order of its own: the job that failed last is on its second page.
  const names = Array.from("abcdefghijkl");
  const at10 = (name: string) => names.indexOf(name) + 10;
  const ended = (name: string) => `2026-11-28T${at10(name)}:00:00Z`;
  // The last to end was queued long before all the others.
  const queued = (name: string) => (name === "l" ? "2026-11-20T10:00:00Z" : `2026-11-28T${at10(name) - 1}:00:00Z`);
  const failing = (name: string) => {
    const last_ended_run = { id: `run_${name}`, state: "timed_out", queued_at: queued(name), ended_at: ended(name) };
    // Its newest runs do not have it: one of them ended before it.
    const newest = {
      id: `r_${name}`,
      state: "failed",
      queued_at: "2026-11-28T09:30:00Z",
      ended_at: "2026-11-28T09:40:00Z",
    };
    return { ...job(name, []), recent_runs: [newest], last_ended_run };
  };
  const stubs = await stubApi(page, {
    [at("jobs")]: {
      json: (params: URLSearchParams) => {
        if (params.get("owner") !== "me" || params.get("failing") !== "true") return { items: [] };
        if (params.get("page_token") === "two") return { items: names.slice(6).map(failing) };
        return { items: names.slice(0, 6).map(failing), next_page_token: "two" };
      },
    },
  });
  await page.goto("/w/acme");
  const needs = rows(page, "Needs you");
  await expect(needs.filter({ hasText: "timed out" })).toHaveCount(4);
  await expect(needs.getByRole("link", { name: /^Open: . timed out$/ })).toHaveCount(4);
  for (const [i, name] of ["l", "k", "j", "i"].entries())
    await expect(needs.nth(i).getByRole("link", { name: `Open: ${name} timed out` })).toHaveAttribute(
      "href",
      `/w/acme/jobs/job_${name}/runs/run_${name}`,
    );
  await expect(main(page).getByRole("link", { name: "All failed jobs" })).toHaveAttribute(
    "href",
    "/w/acme/jobs?failing=1",
  );
  await stubs.idle();
  const asked = stubs.sent.map((s) => new URL(s.request.url())).filter((u) => u.searchParams.has("job"));
  expect(asked).toEqual([]);
});

test("a dashboard that changed right before its charts run is read again, and the newer one runs", async ({ page }) => {
  const overrides: Overrides = { ...BUSY_HOME };
  const stubs = await stubApi(page, overrides);
  const sales = at(`dashboards/${SALES}`);
  const read = (overrides[sales] as unknown as { json: { version: number } }).json;
  const asked: (number | undefined)[] = [];
  await page.route("**/dashboards/*:run", (route) => {
    asked.push((route.request().postDataJSON() as { version?: number }).version);
    if (asked.length > 1) return route.fallback();
    // Somebody saved it after Home's last look: the server starts nothing.
    overrides[sales] = { json: { ...read, version: read.version + 1 } };
    const error = { code: "stale_version", message: "it changed" };
    return route.fulfill({ status: 412, json: { error } });
  });
  await page.goto("/w/acme");
  await expect(main(page).locator(".db-panel svg").first()).toBeVisible({ timeout: 15_000 });
  await stubs.idle();
  expect(asked).toEqual([read.version, read.version + 1]);
});

test("Home starts no compute for its charts", async ({ page }) => {
  const stubs = await stubApi(page, {
    ...BUSY_HOME,
    [at("home")]: { json: { ...HOME, compute: { name: "default", state: "stopped", size: "S" } } },
  });
  await page.goto("/w/acme");
  await expect(rows(page, "Next runs")).toHaveCount(2);
  await stubs.idle();
  expect(runsOf(stubs)).toHaveLength(0);
  await expect(main(page).locator(".db-panel")).toHaveCount(0);
});

test("a compute that stopped since Home was read is not started by the charts", async ({ page }) => {
  const overrides = { ...BUSY_HOME };
  const stubs = await stubApi(page, overrides);
  // The first answer says it runs; every later one that it stopped.
  let reads = 0;
  await page.route(`**/api/v1/w/${WORKSPACE.id}/home`, (route) => {
    reads += 1;
    if (reads === 1) return route.fulfill({ json: { ...HOME, compute: { ...HOME.compute, state: "running" } } });
    return route.fulfill({ json: { ...HOME, compute: { ...HOME.compute, state: "stopped" } } });
  });
  await page.goto("/w/acme");
  await expect.poll(() => reads).toBeGreaterThan(1);
  await expect(rows(page, "Next runs")).toHaveCount(2);
  await stubs.idle();
  expect(runsOf(stubs)).toHaveLength(0);
  await expect(main(page).locator(".db-panel")).toHaveCount(0);
});

test("a compute that stops right before the run is not started, and the charts go away", async ({ page }) => {
  const stubs = await stubApi(page, { ...BUSY_HOME });
  const asked: unknown[] = [];
  await page.route("**/dashboards/*:run", (route) => {
    const sent = route.request().postDataJSON() as { panels: string[]; version: number };
    asked.push(sent);
    const error = { state: "failed", error_class: "KRISHIV_STATEMENT_NOT_RUN", message: "It did not run." };
    return route.fulfill({
      json: { version: sent.version, compute: "default", panels: sent.panels.map((panel) => ({ panel, ...error })) },
    });
  });
  await page.goto("/w/acme");
  await expect.poll(() => asked.length).toBe(1);
  await expect(main(page).locator(".db-panel")).toHaveCount(0);
  await expect(rows(page, "Next runs")).toHaveCount(2);
  await stubs.idle();
  expect(asked).toEqual([expect.objectContaining({ only_running: true })]);
});

test("a dashboard that writes its compute's name in other letters has its charts", async ({ page }) => {
  // The server takes `Default` and `default`, or `ETL-M` and `etl-m`, for one compute.
  for (const compute of ["Default", "ETL-M"]) {
    const sales = at(`dashboards/${SALES}`);
    const stubs = await stubApi(page, { ...BUSY_HOME, [sales]: salesPage({ compute })[sales] ?? {} });
    await page.goto("/w/acme");
    await expect(main(page).locator(".db-panel svg").first()).toBeVisible({ timeout: 15_000 });
    await stubs.idle();
    expect(runsOf(stubs), compute).toHaveLength(1);
  }
});

test("a compute that is about to stop is left to stop", async ({ page }) => {
  const soon = new Date(Date.parse(NOW) + 20_000).toISOString();
  const items = COMPUTES.items.map((c) => (c.name === "default" ? { ...c, idle_stop_at: soon } : c));
  const stubs = await stubApi(page, { ...BUSY_HOME, [at("computes")]: { json: { items } } });
  await page.goto("/w/acme");
  await expect(rows(page, "Next runs")).toHaveCount(2);
  await stubs.idle();
  expect(runsOf(stubs)).toHaveLength(0);
  await expect(main(page).locator(".db-panel")).toHaveCount(0);
});

test("many empty schemas are still a first day, and a table in the last of them is found", async ({ page }) => {
  const schemas = Array.from({ length: 240 }, (_, i) => ({
    id: `sch_${i}`,
    catalog_id: CATALOGS.items[0]?.id,
    name: `s${i}`,
    personal_of: null,
    comment: null,
    version: 1,
  }));
  const empty = Object.fromEntries(schemas.map((s) => [at(`schemas/${s.id}/objects`), EMPTY]));
  const day = {
    ...FIRST_DAY,
    ...empty,
    [at(`catalogs/${CATALOGS.items[0]?.id}/schemas`)]: { json: { items: schemas } },
  };
  // Every schema is read, which takes a while on a busy machine: the answer is awaited, not a time.
  const last = () => page.waitForResponse((r) => r.url().includes("/schemas/sch_239/objects"));
  await stubApi(page, day);
  let read = last();
  await page.goto("/w/acme");
  await read;
  await expect(main(page).getByRole("heading", { name: "There is no data yet" })).toBeVisible();
  const table = { json: { items: [{ id: "obj_t", name: "t", kind: "table" }] } };
  await stubApi(page, { ...day, [at("schemas/sch_239/objects")]: table });
  read = last();
  await page.reload();
  await read;
  await expect(main(page).getByText("Nothing needs you, and nothing is running.")).toBeVisible();
  await expect(main(page).getByRole("heading", { name: "There is no data yet" })).toHaveCount(0);
});

test("a request to decide on a later page needs the person too", async ({ page }) => {
  const [first, ...others] = (ACCESS_REQUESTS_PAGE[at("access-requests")] as { json: { items: object[] } }).json.items;
  await stubApi(page, {
    ...BUSY_HOME,
    [at("access-requests")]: {
      json: (params: URLSearchParams) =>
        params.get("page_token") === "two" ? { items: [first] } : { items: others, next_page_token: "two" },
    },
  });
  await page.goto("/w/acme");
  await expect(main(page).getByRole("link", { name: /^Decide: / })).toHaveCount(2);
  await expect(rows(page, "Needs you").filter({ hasText: "fleet-health" })).toHaveCount(1);
});

for (const width of [1440, 2560, 3440]) {
  test(`at ${width} no row of Home leaves a side empty`, async ({ page }) => {
    await page.setViewportSize({ width, height: 1200 });
    const stubs = await stubApi(page, BUSY_HOME);
    await page.goto("/w/acme");
    await expect(main(page).locator(".db-panel svg").first()).toBeVisible({ timeout: 15_000 });
    await stubs.idle();
    const short = await main(page)
      .locator(".db-flow")
      .evaluate((grid) => {
        const ends = new Map<number, number>();
        for (const part of grid.children) {
          const { top, right } = part.getBoundingClientRect();
          ends.set(Math.round(top), Math.max(ends.get(Math.round(top)) ?? 0, right));
        }
        const edge = grid.getBoundingClientRect().right;
        return [...ends.values()].filter((end) => Math.abs(end - edge) > 1).length;
      });
    expect(short).toBe(0);
  });
}

test("a run that runs is named by its job and says for how long", async ({ page }) => {
  const run = fullRun(300, "running", { started_at: "2026-11-28T17:39:00Z", ended_at: null });
  await stubApi(page, { [at("runs")]: { json: { items: [run] } }, [at("queries")]: EMPTY });
  await page.goto("/w/acme");
  const row = page.getByRole("region", { name: "Running now" }).getByRole("listitem");
  await expect(row.getByRole("link")).toHaveAttribute("href", "/w/acme/jobs/job_daily_device_stats/runs/run_300");
  await expect(row).toContainText("Running");
  await expect(row).toContainText(/2\smin/);
});

test("a query that starts elsewhere and ends while Home is open becomes work to continue", async ({ page }) => {
  const one = { query_id: "q_1", statement_id: "stmt_1", statement_text: "SELECT 1 AS elsewhere", submitted_at: NOW };
  const list = (row: ReturnType<typeof queryRow>) => ({ json: (params: URLSearchParams) => queryList(params, [row]) });
  // Neither the person's last work nor their history has it when Home opens.
  const overrides: Overrides = {
    [at("runs")]: EMPTY,
    [at("home")]: { json: QUIET },
    [at("queries")]: EMPTY,
    [at("jobs")]: EMPTY,
    [at("jobs/fires")]: EMPTY,
  };
  const stubs = await stubApi(page, overrides);
  await page.goto("/w/acme");
  await expect(main(page).getByText("Nothing needs you, and nothing is running.")).toBeVisible();
  await stubs.idle();
  overrides[at("queries")] = list(queryRow({ ...one, state: "running", started_at: NOW }));
  await expect(rows(page, "Running now")).toContainText("SELECT 1 AS elsewhere", { timeout: 15_000 });
  await expect(main(page).getByRole("region", { name: "Continue" })).toHaveCount(0);
  const recent = [{ kind: "query", id: "stmt_1", state: "succeeded", at: NOW }];
  overrides[at("home")] = { json: { ...QUIET, recent } };
  overrides[at("queries")] = list(queryRow({ ...one, state: "finished", started_at: NOW, ended_at: NOW }));
  await expect(rows(page, "Continue")).toContainText("SELECT 1 AS elsewhere", { timeout: 15_000 });
  await expect(main(page).getByText("SELECT 1 AS elsewhere")).toHaveCount(1);
});

test("nothing to show leaves one line", async ({ page }) => {
  await stubApi(page, {
    [at("home")]: { json: QUIET },
    [at("queries")]: EMPTY,
    [at("jobs")]: EMPTY,
    [at("jobs/fires")]: EMPTY,
  });
  await page.goto("/w/acme");
  await expect(main(page).getByText("Nothing needs you, and nothing is running.")).toBeVisible();
  await expect(main(page).getByRole("region")).toHaveCount(0);
});

test("the page says nothing runs only after every list has answered", async ({ page }) => {
  await stubApi(page, {
    [at("home")]: { json: QUIET },
    [at("queries")]: EMPTY,
    [at("jobs")]: EMPTY,
    [at("jobs/fires")]: EMPTY,
  });
  let answer = () => {};
  const held = new Promise<void>((done) => (answer = done));
  await page.route(/\/api\/v1\/w\/[^/]+\/runs\?/, async (route) => {
    await held;
    await route.fallback();
  });
  const asked = page.waitForRequest(/\/runs\?/);
  const home = page.waitForResponse(/\/api\/v1\/w\/[^/]+\/home$/);
  await page.goto("/w/acme");
  await Promise.all([asked, home]);
  const nothing = page.getByRole("main").getByText("Nothing needs you, and nothing is running.");
  await page.waitForTimeout(500);
  await expect(nothing).toHaveCount(0);
  answer();
  await expect(nothing).toBeVisible();
});

test("a query list that cannot be read says so and leaves the recent work without names", async ({ page }) => {
  await stubApi(page);
  // What runs now has a state in its request; the history alone fails.
  let failed = 0;
  await page.route(/\/api\/v1\/w\/[^/]+\/queries\?/, (route) => {
    if (new URL(route.request().url()).searchParams.has("status")) return route.fallback();
    failed += 1;
    return route.fulfill(FAILS);
  });
  await page.goto("/w/acme");
  // The read is repeated twice first.
  await expect(main(page).getByRole("alert")).toHaveCount(1, { timeout: 15_000 });
  // The fourth of the recent work runs now, which was read: it is shown there and not twice.
  const recent = rows(page, "Continue");
  await expect(recent).toHaveCount(3);
  await expect(recent.first()).toContainText("Query");
  expect(failed).toBe(3);
  await expect(main(page).getByText("Nothing needs you, and nothing is running.")).toHaveCount(0);
});

test("a person who cannot be read is an error, not an empty Home", async ({ page }) => {
  await stubApi(page, {
    "GET /api/v1/me": FAILS,
    [at("home")]: { json: QUIET },
    [at("queries")]: EMPTY,
    [at("jobs")]: EMPTY,
    [at("jobs/fires")]: EMPTY,
  });
  await page.goto("/w/acme");
  // The read is repeated twice first, after 1 s and 2 s.
  await expect(page.getByRole("main").getByRole("alert")).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText("Nothing needs you, and nothing is running.")).toHaveCount(0);
});

test("Home that cannot be read says so and still offers the start", async ({ page }) => {
  await stubApi(page, { ...FIRST_DAY, [at("home")]: FAILS });
  await page.goto("/w/acme");
  await expect(main(page).getByRole("alert")).toBeVisible({ timeout: 15_000 });
  await expect(main(page).getByRole("button", { name: "Use sample data" })).toBeVisible();
});

test("tables that cannot be looked for are an error, not a first day", async ({ page }) => {
  await stubApi(page, { ...BUSY_HOME, [at("catalogs")]: FAILS });
  await page.goto("/w/acme");
  // The read is repeated twice first.
  await expect(main(page).getByRole("alert")).toHaveCount(1, { timeout: 15_000 });
  await expect(rows(page, "Continue").first()).toBeVisible();
  await expect(main(page).getByRole("heading", { name: "There is no data yet" })).toHaveCount(0);
});

test("requests that cannot be read are an error, not a quiet day", async ({ page }) => {
  await stubApi(page, { ...BUSY_HOME, [at("access-requests")]: FAILS });
  await page.goto("/w/acme");
  // The read is repeated twice first.
  await expect(main(page).getByRole("alert")).toHaveCount(1, { timeout: 15_000 });
  await expect(rows(page, "Needs you").first()).toBeVisible();
});

test("sample data that is only partly there is still offered", async ({ page }) => {
  const [main_] = CATALOGS.items;
  const samples = { ...main_, id: "cat_samples", name: "samples" };
  const tpch = {
    id: "sch_tpch",
    catalog_id: "cat_samples",
    name: "tpch",
    personal_of: null,
    comment: null,
    version: 1,
  };
  const table = (name: string) => ({ id: `obj_${name}`, name, kind: "table" });
  const has = (...names: string[]) => ({ [at("schemas/sch_tpch/objects")]: { json: { items: names.map(table) } } });
  const begun = {
    ...FIRST_DAY,
    [at("catalogs")]: { json: { items: [samples] } },
    [at("catalogs/cat_samples/schemas")]: { json: { items: [tpch] } },
  };
  // An install makes them in this order, `lineitem` last.
  await stubApi(page, { ...begun, ...has("region", "nation") });
  await page.goto("/w/acme");
  await expect(main(page).getByRole("button", { name: "Use sample data" })).toBeVisible();
  const whole = ["region", "nation", "supplier", "customer", "part", "partsupp", "orders", "lineitem"];
  // All of it, one table of it that the person was given, or a table of their own: each is data.
  for (const names of [whole, ["orders"], ["region", "my_orders"]]) {
    await stubApi(page, { ...begun, ...has(...names) });
    await page.reload();
    await expect(main(page).getByText("Nothing needs you, and nothing is running.")).toBeVisible();
    await expect(main(page).getByRole("heading", { name: "There is no data yet" })).toHaveCount(0);
  }
});

test("the charts are of the dashboard changed last, not of the first by name", async ({ page }) => {
  const row = (n: number) => ({
    ...DASHBOARDS.items[0],
    id: `dash_old_${n}`,
    name: `a_${n}`,
    title: `Old ${n}`,
    updated_at: "2026-01-01T00:00:00Z",
  });
  const last = { ...DASHBOARDS.items.find((one) => one.id === SALES), updated_at: "2026-11-28T17:00:00Z" };
  await stubApi(page, {
    ...BUSY_HOME,
    [at("dashboards")]: {
      json: (params: URLSearchParams) =>
        params.get("page_token") ? { items: [last] } : { items: [1, 2, 3, 4].map(row), next_page_token: "more" },
    },
    ...Object.fromEntries([1, 2, 3, 4].map((n) => [at(`dashboards/dash_old_${n}`), FAILS])),
  });
  await page.goto("/w/acme");
  await expect(main(page).locator(".db-panel").first()).toBeVisible();
});

test("a chart of another dashboard does not show the rows of the last one", async ({ page }) => {
  const overrides: Overrides = { ...BUSY_HOME };
  await stubApi(page, overrides);
  let asked = 0;
  await page.route(`**/dashboards/${MINE.id}:run`, () => {
    asked += 1; // It is not answered: the charts wait.
  });
  await page.goto("/w/acme");
  const tile = (name: string) => main(page).getByRole("region", { name, exact: true });
  await expect(tile("Orders by day").locator("svg").first()).toBeVisible({ timeout: 15_000 });
  // The other one is saved last now, with charts under the same ids.
  const panels = DOCUMENT.panels.map((p) => ({ ...p, title: `Loaded ${p.title}` }));
  const document = { ...DOCUMENT, compute: null, title: MINE.title, panels };
  overrides[at("dashboards")] = {
    json: { items: DASHBOARDS.items.map((d) => (d.id === MINE.id ? { ...d, updated_at: NOW } : d)) },
  };
  overrides[at(`dashboards/${MINE.id}`)] = { json: { ...MINE, document } };
  await page.clock.setFixedTime(Date.parse(NOW) + 6 * 60_000);
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await expect(tile("Loaded Orders by day")).toBeVisible();
  await expect.poll(() => asked).toBe(1);
  await expect(tile("Loaded Orders by day").locator(".db-body")).toHaveAttribute("aria-busy", "true");
  await expect(tile("Loaded Orders by day").getByRole("group")).toHaveCount(0);
});
