// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The SQL page: the person's own queries of the last week, under History.
import { expect, test, type Page } from "@playwright/test";
import { ME, NOW, queryRow, type Overrides } from "./stubs";
import { gate, type Json, WS, open, statement, typeSql } from "./sql-page";

const LAST_TEXT = "SELECT region, count(*) FROM samples.fleet.devices WHERE model = ? GROUP BY region";

const lastRow = (over: Json = {}) =>
  queryRow({
    query_id: "q_last",
    state: "finished",
    statement_text: LAST_TEXT,
    submitted_at: "2026-11-28T17:20:00Z",
    statement_id: "st-1",
    ...over,
  });

const lastList = (...items: unknown[]): Overrides => ({
  [`GET ${WS}/queries`]: { json: { items, next_page_token: null } },
});

/** Opens History from the page's menu. */
async function history(page: Page) {
  await page.getByRole("button", { name: "More actions: New query" }).click();
  await page.getByRole("menuitem", { name: "History" }).click();
  return page.getByRole("complementary", { name: "History" });
}

test("History shows the result of a query that ran before, without a new run", async ({ page }) => {
  const calls = await open(page, {}, lastList(lastRow()));
  const past = await history(page);
  await past.getByRole("button", { name: LAST_TEXT }).click();
  await expect(page.getByRole("region", { name: "Result rows" }).getByRole("row")).toHaveCount(4);
  expect(calls.filter((c) => c.method === "POST")).toEqual([]);
});

for (const state of ["failed", "cancelled"] as const) {
  test(`a ${state} query of History that is still kept offers its text`, async ({ page }) => {
    const error = { class: "UNRESOLVED_COLUMN", sqlstate: "42703", message: "There is no column model." };
    const ended = () => statement(state, state === "failed" ? { error } : {});
    const calls = await open(page, { state: ended }, lastList(lastRow({ state })));
    const past = await history(page);
    await past.getByRole("button", { name: LAST_TEXT }).click();
    await page.getByRole("main").getByRole("button", { name: "Open its text" }).click();
    await expect(page.getByRole("textbox", { name: /SQL/ })).toContainText(LAST_TEXT);
    expect(calls.filter((c) => c.method === "POST")).toEqual([]);
  });
}

test("a query of History answered after a newer run does not take its place", async ({ page }) => {
  const { held, open: answer } = gate();
  const calls = await open(page, {}, lastList(lastRow({ statement_id: "st-old" })));
  let asked = 0;
  const old = (url: URL) => url.pathname === `${WS}/statements/st-old`;
  await page.route(old, async (route) => {
    asked++;
    await held;
    return route.fulfill({ json: { ...statement("succeeded", { row_count: 3 }), id: "st-old" } });
  });
  const past = await history(page);
  await past.getByRole("button", { name: LAST_TEXT }).click();
  await expect.poll(() => asked).toBe(1);
  await typeSql(page, "SELECT 'newer'");
  await page.getByRole("button", { name: "Run", exact: true }).click();
  const rows = page.getByRole("region", { name: "Result rows" }).getByRole("row");
  await expect(rows).toHaveCount(4);
  const late = page.waitForResponse((r) => old(new URL(r.url())));
  answer();
  await late;
  // One more round of the page: the late answer would have asked for its rows by then.
  await page.evaluate(() => new Promise((r) => setTimeout(r, 500)));
  await expect(rows).toHaveCount(4);
  expect(calls.filter((c) => c.path.includes("st-old"))).toEqual([]);
});

test("History that could not learn who is signed in asks for that again", async ({ page }) => {
  const over: Overrides = {
    ...lastList(lastRow()),
    "GET /api/v1/me": { status: 503, json: { error: { code: "KRISHIV_UNAVAILABLE", message: "x" } } },
  };
  await open(page, {}, over);
  const past = await history(page);
  await expect(past.getByRole("alert")).toBeVisible({ timeout: 10_000 });
  over["GET /api/v1/me"] = { json: ME };
  await past.getByRole("button", { name: "Try again" }).click();
  // Whoever it is may be another person: the page starts afresh, and History is closed.
  await expect(past).toHaveCount(0);
  await history(page);
  await expect(past.getByRole("button", { name: LAST_TEXT })).toBeVisible();
});

test("History stays when a later read of who is signed in fails", async ({ page }) => {
  await page.clock.install({ time: new Date(NOW) });
  const over: Overrides = { ...lastList(lastRow()), "GET /api/v1/me": { json: ME } };
  await open(page, {}, over);
  const past = await history(page);
  await expect(past.getByRole("button", { name: LAST_TEXT })).toBeVisible();
  over["GET /api/v1/me"] = { status: 503, json: { error: { code: "KRISHIV_UNAVAILABLE", message: "x" } } };
  let failed = 0;
  page.on("response", (r) => {
    if (new URL(r.url()).pathname === "/api/v1/me" && r.status() === 503) failed++;
  });
  await page.clock.fastForward(31_000);
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  // The read and its two more tries.
  await expect.poll(() => failed, { timeout: 10_000 }).toBe(3);
  await page.evaluate(() => new Promise((r) => setTimeout(r, 500)));
  await expect(past.getByRole("alert")).toHaveCount(0);
  await expect(past.getByRole("button", { name: LAST_TEXT })).toBeVisible();
});

test("a text of History opens alone in a new query nobody typed in, on a server without files", async ({ page }) => {
  // Who is signed in is known only after the editor shows: the console's own text comes in then.
  const { held, open: answer } = gate();
  await page.route(
    (url) => url.pathname === "/api/v1/me",
    async (route) => {
      await held;
      return route.fallback();
    },
  );
  const error = { class: "UNRESOLVED_COLUMN", sqlstate: "42703", message: "There is no column model." };
  const opened = open(page, { state: () => statement("failed", { error }) }, lastList(lastRow({ state: "failed" })));
  const editor = page.getByRole("textbox", { name: "SQL statement" });
  await expect(editor).toBeVisible();
  answer();
  await opened;
  await expect(editor).toContainText("current_date()");
  const past = await history(page);
  await past.getByRole("button", { name: LAST_TEXT }).click();
  await page.getByRole("main").getByRole("button", { name: "Open its text" }).click();
  await expect(editor).toContainText(LAST_TEXT);
  await expect(editor).not.toContainText("current_date()");
});

test("History asks the server only for what was typed in an editor", async ({ page }) => {
  await open(page, {}, lastList(lastRow()));
  const asked = page.waitForRequest((r) => new URL(r.url()).pathname === `${WS}/queries`);
  await history(page);
  expect(new URL((await asked).url()).searchParams.get("source")).toBe("sql_editor");
});

test("History goes on past its first page, with the same week", async ({ page }) => {
  await open(page, {}, lastList());
  const asked: (string | null)[][] = [];
  let fails = true;
  await page.route(
    (url) => url.pathname === `${WS}/queries`,
    (route) => {
      const q = new URL(route.request().url()).searchParams;
      const token = q.get("page_token");
      asked.push([token, q.get("from")]);
      // The first page has no text yet; the last one fails once.
      if (token === "p3" && fails) {
        fails = false;
        return route.fulfill({ status: 503, json: { error: { code: "KRISHIV_UNAVAILABLE", message: "no" } } });
      }
      const row = (n: string, text: string | null) =>
        lastRow({ id: `cmp-2/s-1/${n}`, query_id: n, statement_text: text, ended_at: "2026-11-28T17:21:00Z" });
      const [items, next] =
        token === null
          ? [[row("q_1", null)], "p2"]
          : token === "p2"
            ? [[row("q_2", "SELECT 2")], "p3"]
            : [[row("q_3", "SELECT 3")], null];
      return route.fulfill({ json: { items, next_page_token: next } });
    },
  );
  const past = await history(page);
  await expect(past.getByRole("button", { name: "SELECT 2" })).toBeVisible();
  await expect(past).not.toContainText("You ran no query");
  await past.getByRole("button", { name: "Show more" }).click();
  await expect(past.getByRole("alert")).toHaveText("The history did not load.");
  await past.getByRole("button", { name: "Show more" }).click();
  await expect(past.getByRole("button", { name: "SELECT 3" })).toBeVisible();
  await expect(past.getByRole("button", { name: "SELECT 2" })).toBeVisible();
  await expect(past.getByRole("button", { name: "Show more" })).toHaveCount(0);
  await expect(past.locator(".sqlx-hist")).toBeFocused();
  expect(asked.map(([token]) => token)).toEqual([null, "p2", "p3", "p3"]);
  expect(new Set(asked.map(([, from]) => from)).size).toBe(1);
});

test("the end of History does not take the focus from where the person went on to", async ({ page }) => {
  const last = gate();
  await open(page, {}, lastList());
  await page.route(
    (url) => url.pathname === `${WS}/queries`,
    async (route) => {
      const first = !new URL(route.request().url()).searchParams.has("page_token");
      if (!first) await last.held;
      const row = lastRow({ id: `cmp-2/s-1/${first}`, statement_text: first ? "SELECT 1" : "SELECT 2" });
      await route.fulfill({ json: { items: [row], next_page_token: first ? "p2" : null } });
    },
  );
  const past = await history(page);
  await past.getByRole("button", { name: "Show more" }).click();
  const editor = page.getByRole("textbox", { name: "SQL statement" });
  await editor.click();
  last.open();
  await expect(past.getByRole("button", { name: "SELECT 2" })).toBeVisible();
  await expect(past.getByRole("button", { name: "Show more" })).toHaveCount(0);
  await expect(editor).toBeFocused();
});

test("a kept query of History offers its text also to somebody who may use no compute any more", async ({ page }) => {
  const error = { class: "UNRESOLVED_COLUMN", sqlstate: "42703", message: "There is no column model." };
  await open(
    page,
    { state: () => statement("failed", { error }) },
    { ...lastList(lastRow({ state: "failed" })), [`GET ${WS}/computes`]: { json: { items: [] } } },
  );
  await expect(page.getByRole("heading", { name: "No compute to run on" })).toBeVisible();
  const past = await history(page);
  await past.getByRole("button", { name: LAST_TEXT }).click();
  await page.getByRole("main").getByRole("button", { name: "Open its text" }).click();
  await expect(page.getByRole("textbox", { name: /SQL/ })).toContainText(LAST_TEXT);
});

test("on a phone History opens over the page and fits it", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page, {}, lastList(lastRow()));
  await page.getByRole("button", { name: "More actions: New query" }).click();
  await page.getByRole("menuitem", { name: "History" }).click();
  const past = page.getByRole("dialog", { name: "History" });
  await expect(past.getByRole("button", { name: LAST_TEXT })).toBeInViewport();
  await past.getByRole("button", { name: LAST_TEXT }).click();
  await expect(past).toHaveCount(0);
  await expect(page.getByRole("region", { name: "Result rows" })).toBeVisible();
});

for (const [status, code] of [
  [404, "KRISHIV_NOT_FOUND"],
  [410, "KRISHIV_STATEMENT_EXPIRED"],
] as const) {
  test(`a query whose result is gone (${status}) says so and offers its text, which does not run`, async ({ page }) => {
    // The text is the list's own: the bare query id may name another compute's query.
    const other = lastRow({ statement_text: "SELECT 'another compute'" });
    const calls = await open(page, {}, { ...lastList(lastRow()), [`GET ${WS}/queries/q_last`]: { json: other } });
    await page.route(
      (url) => url.pathname === `${WS}/statements/st-1`,
      (route) => route.fulfill({ status, json: { error: { code, message: "gone" } } }),
    );
    const past = await history(page);
    await past.getByRole("button", { name: LAST_TEXT }).click();
    await expect(past.getByRole("alert")).toHaveText("Its result is no longer kept. Open its text to run it again.");
    await past.getByRole("button", { name: "Open its text" }).click();
    await expect(page.getByRole("textbox", { name: /SQL/ })).toContainText(LAST_TEXT);
    expect(calls.filter((c) => c.method === "POST")).toEqual([]);
  });
}

test("two computes' queries with one query id are two rows, each with its own result", async ({ page }) => {
  const other = lastRow({
    id: "cmp-3/s-1/q_last",
    compute_id: "cmp-3",
    statement_text: "SELECT 7",
    statement_id: null,
  });
  await open(page, {}, lastList(lastRow({ id: "cmp-2/s-1/q_last" }), other));
  const past = await history(page);
  await past.getByRole("button", { name: "SELECT 7" }).click();
  await expect(past.getByRole("alert")).toHaveCount(1);
  await expect(past.getByRole("listitem").filter({ hasText: "SELECT 7" }).getByRole("alert")).toBeVisible();
});

test("History reads its list again when a query is sent and when it ends", async ({ page }) => {
  let state = "running";
  await open(page, { state: () => statement(state, { row_count: 3, elapsed_ms: 10 }) }, lastList());
  let reads = 0;
  await page.route(
    (url) => url.pathname === `${WS}/queries`,
    (route) => {
      reads++;
      return route.fulfill({ json: { items: reads < 3 ? [] : [lastRow()], next_page_token: null } });
    },
  );
  const past = await history(page);
  await expect(past).toContainText("You ran no query in the last week.");
  expect(reads).toBe(1);
  await typeSql(page, LAST_TEXT);
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect.poll(() => reads).toBe(2);
  state = "succeeded";
  await expect(past.getByRole("button", { name: LAST_TEXT })).toBeVisible();
  expect(reads).toBe(3);
});

test("a query that ended while the list was read is one row, and one whose text comes later is read again", async ({
  page,
}) => {
  const live = lastRow({ phase: "live", state: "running", ended_at: null });
  const late = { id: "cmp-2/s-1/q_late", query_id: "q_late", ended_at: NOW };
  await open(page, {}, lastList());
  let reads = 0;
  await page.route(
    (url) => url.pathname === `${WS}/queries`,
    (route) => {
      reads++;
      const text = reads < 2 ? null : "SELECT 'late'";
      const items = [...(reads < 2 ? [live] : []), lastRow(), lastRow({ ...late, statement_text: text })];
      return route.fulfill({ json: { items, next_page_token: null } });
    },
  );
  const past = await history(page);
  await expect(past.getByRole("button", { name: LAST_TEXT })).toHaveCount(1);
  await expect(past.getByRole("button", { name: "SELECT 'late'" })).toBeVisible({ timeout: 15_000 });
  await expect(past.getByRole("listitem")).toHaveCount(2);
});

test("text that cannot be opened says so, and can be asked for again", async ({ page }) => {
  const over: Overrides = { ...lastList(lastRow({ statement_id: null })), "GET /api/v1/me": { json: ME } };
  const calls = await open(page, {}, over);
  const past = await history(page);
  await past.getByRole("button", { name: LAST_TEXT }).click();
  // The text goes into the new query of whoever is signed in, so that is asked first.
  over["GET /api/v1/me"] = { status: 503, json: { error: { code: "KRISHIV_UNAVAILABLE", message: "x" } } };
  await past.getByRole("button", { name: "Open its text" }).click();
  await expect(past.getByRole("alert")).toHaveCount(2, { timeout: 10_000 });
  await expect(past.getByRole("button", { name: "Open its text" })).toBeEnabled();
  expect(calls.filter((c) => c.method === "POST")).toEqual([]);
  over["GET /api/v1/me"] = { json: ME };
  await past.getByRole("button", { name: "Open its text" }).click();
  await expect(page.locator(".cm-content")).toContainText(LAST_TEXT);
});

test("History says when there is none, and when it cannot be read", async ({ page }) => {
  await open(page, {}, lastList());
  const past = await history(page);
  await expect(past).toContainText("You ran no query in the last week.");
  await page.route(
    (url) => url.pathname === `${WS}/queries`,
    (route) => route.fulfill({ status: 403, json: { error: { code: "KRISHIV_FORBIDDEN", message: "no" } } }),
  );
  await page.reload();
  const again = await history(page);
  await expect(again.getByRole("alert")).toHaveText("The history did not load.");
  await expect(again.getByRole("button", { name: "Try again" })).toBeVisible();
});
