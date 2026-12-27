// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Queries and Query against the served `GET …/queries` (`QueryRecord`): the tasks of queries.notes.html (name
// a failure's error class; the Source filter; a shareable address; a phone) and the Query page's (what it took,
// its text, its job run), with its states (failed, not found). Cancel only for my own console statement's
// query, through that statement (someone else's has no cancel route yet); the plan, profile and error message wait
// for the engine's GetQuery route (the page leaves them out until the record holds them).
import { expect, test, type Page } from "@playwright/test";
import { CAPABILITIES, ME, NOW, QUERIES, QUERY_RECORD, queryList, queryRow, stubApi, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const MONITOR = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: { ...CAPABILITIES, monitor: ["etl-m"] } },
};

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

const listCalls = (stubs: Awaited<ReturnType<typeof stubApi>>) =>
  stubs.sent
    .filter((s) => s.method === "GET" && s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries")
    .map((s) => new URL(s.request.url()).searchParams);

test("my queries first: the live block on top, a failure names its error class", async ({ page }) => {
  const stubs = await open(page, "/w/acme/queries");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Queries");
  // No introduction: whose queries these are and what the columns count is in the help.
  await page.getByRole("button", { name: "Help: Queries" }).click();
  await expect(page.getByText("You see your own queries. Data read is what a query read from storage.")).toBeVisible();
  await page.keyboard.press("Escape");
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

const CANCEL = "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/stmt_01jdf2qk7m9x4v8c3n5b6t0wz1:cancel";
const statementAnswer = (state: string) => ({
  json: { id: "stmt_01jdf2qk7m9x4v8c3n5b6t0wz1", state, compute: "etl-m", submitted_at: "2026-11-28T17:40:40Z" },
});

test("my own query is cancelled at once through its statement, and the lists read again", async ({ page }) => {
  const stubs = await open(page, "/w/acme/queries", { [CANCEL]: statementAnswer("cancelled") });
  const reads = listCalls(stubs).length;
  await page
    .getByRole("button", {
      name: "Cancel the query SELECT region, percentile(temp_c, 0.95) FROM samples.fleet.readings GROUP BY region",
    })
    .click();
  // No question first: it is my own.
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expect
    .poll(() => stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith(":cancel")).map((s) => s.path))
    .toEqual(["/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/stmt_01jdf2qk7m9x4v8c3n5b6t0wz1:cancel"]);
  await expect.poll(() => listCalls(stubs).length).toBeGreaterThan(reads);
  await expect(page.getByRole("alert")).toHaveCount(0);
});

test("a query that finished before the cancel says so", async ({ page }) => {
  await open(page, "/w/acme/queries", { [CANCEL]: statementAnswer("succeeded") });
  await page.getByRole("button", { name: /^Cancel the query SELECT region/ }).click();
  await expect(page.getByText("The query had already finished.")).toBeVisible();
});

test("a refused cancel names why", async ({ page }) => {
  await open(page, "/w/acme/queries", {
    [CANCEL]: {
      status: 500,
      json: { error: { code: "KRISHIV_STATEMENT_FAILED", message: "The compute is not reachable." } },
    },
  });
  await page.getByRole("button", { name: /^Cancel the query SELECT region/ }).click();
  await expect(page.getByText("Could not cancel the query. The compute is not reachable.")).toBeVisible();
});

/** My files on the data plane for a test that only creates: tickets, then `PUT` with `If-None-Match: *`. */
async function myFiles(page: Page, taken: readonly string[] = []) {
  const files = new Map<string, string>(taken.map((p) => [p, ""]));
  const puts: { path: string; text: string }[] = [];
  await page.route(
    (url) => url.pathname === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/tickets",
    async (route) => {
      const path = encodeURIComponent(String((route.request().postDataJSON() as { path: string }).path));
      await route.fulfill({
        json: { ticket: "tk-1", url: `/data/v1/acme/me.files/${path}`, expires_at: "2026-11-29T18:00:00Z" },
      });
    },
  );
  await page.route(
    (url) => url.pathname.startsWith("/data/v1/acme/me.files/"),
    async (route) => {
      const req = route.request();
      const path = decodeURIComponent(new URL(req.url()).pathname.slice("/data/v1/acme/me.files/".length));
      if (req.method() === "GET") {
        const text = files.get(path);
        return text === undefined
          ? route.fulfill({ status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } } })
          : route.fulfill({ body: text, headers: { "Content-Type": "text/plain", ETag: '"v1"' } });
      }
      const text = req.postData() ?? "";
      if (files.has(path))
        return route.fulfill({ status: 409, json: { error: { code: "KRISHIV_FILE_CHANGED", message: "taken" } } });
      puts.push({ path, text });
      files.set(path, text);
      return route.fulfill({ json: { file_id: `fil-${path}`, path, version: "s1", version_token: "v1" } });
    },
  );
  return puts;
}

test("run again opens a cancelled query's text in the SQL editor, never runs the masked text", async ({ page }) => {
  const text = "DELETE FROM main.ops.readings WHERE day < ?";
  const cx = QUERIES.find((r) => r.query_id === "q_cx1");
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_cx1": { json: { ...cx, statement_text: text } },
  });
  // The person's own "Untitled.sql" is there already: the text takes the next free name.
  const puts = await myFiles(page, ["Untitled.sql"]);
  await page.goto("/w/acme/queries");
  await stubs.settled();
  await page
    .getByRole("button", { name: /^Run again: open the query SELECT \* FROM samples\.orders_10gb.* in the SQL editor/ })
    .click();
  await expect(page).toHaveURL(/\/w\/acme\/sql\/Untitled%202\.sql$/);
  const masked = "-- The text as the query's record keeps it: its values are masked. Check them before you run it.";
  expect(puts).toEqual([{ path: "Untitled 2.sql", text: `${masked}\n${text}\n` }]);
  await expect(page.getByRole("textbox", { name: /SQL/ })).toContainText(text);
  // Nothing ran: the person checks the text and runs it there.
  expect(
    stubs.sent.some((s) => s.method === "POST" && s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements"),
  ).toBe(false);
  // The server reads a record by the engine's id alone.
  const read = stubs.sent.find(
    (s) => s.method === "GET" && s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_cx1",
  );
  expect(new URL(read?.request.url() ?? "http://x").search).toBe("");
});

test("run again on a server without files opens the text in a new tab of the editor, and shows no error", async ({
  page,
}) => {
  const text = "DELETE FROM main.ops.readings WHERE day < ?";
  const cx = QUERIES.find((r) => r.query_id === "q_cx1");
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_cx1": { json: { ...cx, statement_text: text } },
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/tickets": {
      status: 404,
      json: { error: { code: "not_found", message: "not found", support_id: "s-404" } },
    },
  });
  await page.goto("/w/acme/queries");
  await stubs.settled();
  await page
    .getByRole("button", { name: /^Run again: open the query SELECT \* FROM samples\.orders_10gb.* in the SQL editor/ })
    .click();
  await expect(page).toHaveURL(/\/w\/acme\/sql$/);
  await expect(page.getByRole("textbox", { name: /SQL/ })).toContainText(text);
  await expect(page.getByRole("alert")).toHaveCount(0);
  expect(stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith("/statements"))).toEqual([]);
});

test("a record with no text cannot run again, and says so in words", async ({ page }) => {
  const cx = QUERIES.find((r) => r.query_id === "q_cx1");
  await open(page, "/w/acme/queries", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_cx1": { json: { ...cx, statement_text: null } },
  });
  await page.getByRole("button", { name: /^Run again: open the query SELECT \* FROM samples\.orders_10gb/ }).click();
  await expect(page.getByText("Could not open the query in the SQL editor. Its record holds no text.")).toBeVisible();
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

test("a query that ends above the ones shown waits behind a button and moves no row", async ({ page }) => {
  await open(page, "/w/acme/queries");
  const finished = page.getByRole("region", { name: "Finished queries", exact: true });
  const grid = page.getByRole("region", { name: "List of finished queries", exact: true });
  await expect(grid.getByRole("row")).toHaveCount(5);
  const before = await grid.getByRole("row").allInnerTexts();
  // From the heading: the ended query leaves the live block above, which moves the whole section up.
  const below = async () => {
    const heading = await finished.getByRole("heading", { level: 2 }).boundingBox();
    const row = await grid.getByRole("row").nth(1).boundingBox();
    return heading && row ? row.y - heading.y : null;
  };
  const y = await below();
  expect(y).not.toBeNull();
  // Its end puts it first, as the server lists the newest first.
  const wait = QUERIES.find((r) => r.query_id === "q_wait1");
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries?*", async (route) => {
    const list = queryList(new URL(route.request().url()).searchParams);
    const rest = list.items.filter((r) => r.query_id !== "q_wait1");
    const ended = wait ? [{ ...wait, phase: "history", state: "finished", ended_at: NOW }] : [];
    await route.fulfill({ json: { items: [...ended, ...rest] } });
  });
  const more = finished.getByRole("button", { name: "1 new query" });
  await expect(more).toBeVisible({ timeout: 15_000 });
  expect(await grid.getByRole("row").allInnerTexts()).toEqual(before);
  expect(await below()).toBe(y);
  await fitsEverywhere(page, more);
  await more.click();
  await expect(more).toHaveCount(0);
  await expect(finished.getByRole("heading", { level: 2 })).toBeFocused();
  await expect(grid.getByRole("row").nth(1)).toContainText("percentile");
  await expect(grid.getByRole("row")).toHaveCount(6);
});

test("a query that starts above the live ones waits too, and the heading counts the rows shown", async ({ page }) => {
  await open(page, "/w/acme/queries");
  const live = page.getByRole("region", { name: "Running and queued" });
  const count = live.getByRole("heading", { level: 2 }).locator(".k-badge");
  await expect(live.getByRole("listitem")).toHaveCount(1);
  await expect(count).toHaveText("1");
  const y = (await live.getByRole("listitem").boundingBox())?.y;
  const wait = QUERIES.find((r) => r.query_id === "q_wait1");
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries?*", async (route) => {
    const params = new URL(route.request().url()).searchParams;
    const list = queryList(params);
    const later = { id: "q_wait2", query_id: "q_wait2", submitted_at: "2026-11-28T17:40:50Z" };
    const above = wait && params.get("status") === "queued" ? [{ ...wait, ...later }] : [];
    await route.fulfill({ json: { items: [...above, ...list.items] } });
  });
  const more = live.getByRole("button", { name: "1 new query" });
  await expect(more).toBeVisible({ timeout: 15_000 });
  await expect(live.getByRole("listitem")).toHaveCount(1);
  expect((await live.getByRole("listitem").boundingBox())?.y).toBe(y);
  await expect(count).toHaveText("1");
  await more.click();
  await expect(live.getByRole("listitem")).toHaveCount(2);
  await expect(count).toHaveText("2");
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

test("an address with filters opens the same list", async ({ page }) => {
  const stubs = await open(page, "/w/acme/queries?person=everyone&status=failed&compute=etl-m", MONITOR);
  await expect(page.getByLabel("Person")).toHaveValue("everyone");
  await expect(page.getByLabel("Status")).toHaveValue("failed");
  await expect(page.getByRole("group", { name: "Filter queries" }).getByLabel("Compute")).toHaveValue("etl-m");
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

test.describe("the Query page", () => {
  test("names what the query took, where it ran and its text", async ({ page }) => {
    await open(page, "/w/acme/queries/q_7f3a91");
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Which devices reported late yesterday?");
    await expect(page.getByRole("region", { name: "SQL of the query" })).toContainText("USING (device_id)");
    const main = page.getByRole("main");
    await expect(main).toContainText(/Duration\s*1\.4 s/);
    const fact = (label: string) =>
      page.locator(".k-facts > div", { has: page.locator("dt", { hasText: label }) }).locator("dd");
    await expect(fact("Data read")).toHaveText("312 MiB");
    await expect(fact("Rows read")).toHaveText("24");
    await expect(main).toContainText(/CPU time\s*9\.8 s/);
    // What a reader of the link gets is said before it is copied.
    await expect(page.getByText("People you send the link to see the query, not its result.")).toBeVisible();
    const connected = page.getByRole("complementary", { name: "Connected" });
    await expect(connected.getByRole("link", { name: "default" })).toHaveAttribute("href", "/w/acme/computes/default");
    await expect(connected.getByRole("link")).toHaveCount(1);
    // The engine's profile and plan have no served route yet: nothing stands in for them.
    await expect(page.getByRole("heading", { name: "Profile" })).toHaveCount(0);
    await expect(page.getByRole("heading", { name: "Plan" })).toHaveCount(0);
  });

  test("a job's query links the run it belongs to", async ({ page }) => {
    await open(page, "/w/acme/queries/q_7f3a91", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_7f3a91": {
        json: { ...QUERY_RECORD, job_id: "job_daily_device_stats", job_run_id: "run_7" },
      },
    });
    await expect(
      page.getByRole("complementary", { name: "Connected" }).getByRole("link", { name: "Job run" }),
    ).toHaveAttribute("href", "/w/acme/jobs/job_daily_device_stats/runs/run_7");
  });

  test("a failed query shows its error class and what to do", async ({ page }) => {
    await open(page, "/w/acme/queries/q_7f3a91", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_7f3a91": {
        json: { ...QUERY_RECORD, state: "failed", error_class: "INSUFFICIENT_PERMISSIONS" },
      },
    });
    const panel = page.getByRole("region", { name: "The query failed" });
    await expect(panel).toContainText("INSUFFICIENT_PERMISSIONS");
    await expect(panel).toContainText("Your access does not include something this statement needs.");
    await expect(panel).not.toContainText("Where");
    await expect(panel.getByText("Why can't I?")).toHaveCount(0);
  });

  test("an id the person may not see is one not-found page", async ({ page }) => {
    await open(page, "/w/acme/queries/q_nope");
    await expect(page.getByRole("heading", { level: 1, name: "No such query" })).toBeVisible();
    await expect(page.getByRole("link", { name: "Back to Queries" })).toHaveAttribute("href", "/w/acme/queries");
  });
});
