// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What a person does with a query of the list: stop it, open its text in SQL.
import { expect, test, type Page } from "@playwright/test";
import { CAPABILITIES, followLink, ME, NOW, QUERIES, stubApi } from "./stubs";
import { open, listCalls } from "./queries-page";
import { fitsEverywhere } from "./widths";

const CANCEL = "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/stmt_01jdf2qk7m9x4v8c3n5b6t0wz1:cancel";

const statementAnswer = (state: string) => ({
  json: { id: "stmt_01jdf2qk7m9x4v8c3n5b6t0wz1", state, compute: "etl-m", submitted_at: "2026-11-28T17:40:40Z" },
});

/** The row of a query opened, on a window wide enough to show it beside the list. */
async function openRow(page: Page, text: string) {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.locator("li.k-item").filter({ hasText: text }).getByRole("button").click();
  return page.getByRole("complementary", { name: "Query" });
}
const CX = "SELECT * FROM samples.orders_10gb";

test("my own query is stopped at once through its statement, and the lists read again", async ({ page }) => {
  const stubs = await open(page, "/w/acme/queries", { [CANCEL]: statementAnswer("cancelled") });
  const side = await openRow(page, "SELECT region, percentile");
  const reads = listCalls(stubs).length;
  await side.getByRole("button", { name: "Stop" }).click();
  // No question first: it is my own.
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expect
    .poll(() => stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith(":cancel")).map((s) => s.path))
    .toEqual([CANCEL.slice("POST ".length)]);
  await expect.poll(() => listCalls(stubs).length).toBeGreaterThan(reads);
  await expect(page.getByRole("alert")).toHaveCount(0);
});

test("somebody else's query has no Stop: no route of the server stops it", async ({ page }) => {
  await open(page, "/w/acme/queries", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: { ...CAPABILITIES, monitor: ["etl-m"] } },
  });
  const side = await openRow(page, "Priya Shah, in a job");
  await expect(side).toContainText("Priya Shah");
  await expect(side.getByRole("button", { name: "Stop" })).toHaveCount(0);
});

test("a query that ended before it was stopped says so", async ({ page }) => {
  await open(page, "/w/acme/queries", { [CANCEL]: statementAnswer("succeeded") });
  const side = await openRow(page, "SELECT region, percentile");
  await side.getByRole("button", { name: "Stop" }).click();
  await expect(side.getByText("The query had ended before it could be stopped.")).toBeVisible();
});

test("a query that cannot be stopped says why", async ({ page }) => {
  await open(page, "/w/acme/queries", {
    [CANCEL]: {
      status: 500,
      json: { error: { code: "KRISHIV_STATEMENT_FAILED", message: "The compute is not reachable." } },
    },
  });
  const side = await openRow(page, "SELECT region, percentile");
  await side.getByRole("button", { name: "Stop" }).click();
  await expect(side.getByRole("alert")).toContainText("The query could not be stopped");
  await expect(side.getByRole("alert")).toContainText("The compute is not reachable.");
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

test("a query's page shows its tag, and a query without one shows none", async ({ page }) => {
  const cx = QUERIES.find((r) => r.query_id === "q_cx1");
  await page.clock.setFixedTime(new Date(NOW));
  const at = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_cx1";
  await stubApi(page, { [at]: { json: { ...cx, query_tag: "nightly" } } });
  await page.goto("/w/acme/queries/q_cx1");
  await expect(page.getByText("Tag: nightly")).toBeVisible();
  await stubApi(page, { [at]: { json: cx } });
  await page.reload();
  await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
  await expect(page.getByText(/^Tag:/)).toHaveCount(0);
});

test("the longest tag fits every screen of the query's page", async ({ page }) => {
  const cx = QUERIES.find((r) => r.query_id === "q_cx1");
  // The longest a tag can be, with no place to break at.
  const tag = "nightly_".repeat(16);
  const tagged = { ...cx, query_tag: tag };
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page, {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_cx1": { json: tagged },
  });
  await page.goto("/w/acme/queries/q_cx1");
  await expect(page.getByText(`Tag: ${tag}`)).toBeVisible();
  await fitsEverywhere(page, page.locator(".k-page"));
});

test("Open in SQL opens a query's text in the editor, and never runs the masked text", async ({ page }) => {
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
  await (await openRow(page, CX)).getByRole("button", { name: "Open in SQL" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql\/Untitled%202\.sql$/);
  const masked = "-- The text as the query's record keeps it: its values are masked. Check them before you run it.";
  expect(puts).toEqual([{ path: "Untitled 2.sql", text: `${masked}\n${text}\n` }]);
  await expect(page.getByRole("textbox", { name: /SQL/ })).toContainText(text);
  // Nothing ran: the person checks the text and runs it there.
  expect(
    stubs.sent.some((s) => s.method === "POST" && s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements"),
  ).toBe(false);
  // The engine's id is unique within a session only, so the compute and the session go with it.
  const read = stubs.sent.find(
    (s) => s.method === "GET" && s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_cx1",
  );
  expect(new URL(read?.request.url() ?? "http://x").search).toBe("?compute=cmp-1&session=s-1");
});

for (const where of ["its page", "the panel"])
  test(`a query that may no longer be read is not opened in SQL from ${where}`, async ({ page }) => {
    const cx = QUERIES.find((r) => r.query_id === "q_cx1");
    const at = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_cx1";
    const answers: NonNullable<Parameters<typeof stubApi>[1]> = { [at]: { json: cx } };
    await page.clock.setFixedTime(new Date(NOW));
    const stubs = await stubApi(page, answers);
    const puts = await myFiles(page);
    const own = where === "its page";
    await page.goto(own ? "/w/acme/queries/q_cx1" : "/w/acme/queries");
    await stubs.settled();
    const place = own ? page.getByRole("main") : await openRow(page, CX);
    await expect(place).toContainText(CX);
    const button = place.getByRole("button", { name: own ? "Open in the SQL editor" : "Open in SQL" });
    await expect(button).toBeVisible();
    // The right to read it ends while its text is on the screen.
    answers[at] = { status: 404, json: { error: { code: "not_found", message: "No such query." } } };
    await button.click();
    await expect(place).toContainText(own ? "No such query" : "It is not here any more");
    await expect(button).toHaveCount(0);
    await expect(page).toHaveURL(/\/w\/acme\/queries/);
    expect(puts).toEqual([]);
  });

test("Open in SQL on a server without files opens the text in a new tab of the editor, and shows no error", async ({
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
  await (await openRow(page, CX)).getByRole("button", { name: "Open in SQL" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql$/);
  await expect(page.getByRole("textbox", { name: /SQL/ })).toContainText(text);
  await expect(page.getByRole("alert")).toHaveCount(0);
  expect(stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith("/statements"))).toEqual([]);
});

test("run again on a server without files shows the text, not the saved query that was open last", async ({ page }) => {
  const text = "DELETE FROM main.ops.readings WHERE day < ?";
  const cx = QUERIES.find((r) => r.query_id === "q_cx1");
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_cx1": { json: { ...cx, statement_text: text } },
  });
  await page.goto("/w/acme/sql/query:volume");
  await expect(page.getByRole("heading", { level: 1 })).toContainText("volume");
  await followLink(page, "/w/acme/queries");
  await stubs.settled();
  await page.getByRole("button", { name: /^Run again: open the query SELECT \* FROM samples\.orders_10gb/ }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql$/);
  await expect(page.getByRole("textbox", { name: /SQL/ })).toContainText(text);
  // Asked for once: the next visit opens the tab that showed last.
  await page.goBack();
  await followLink(page, "/w/acme/sql");
  await expect(page.getByRole("textbox", { name: /SQL/ })).toContainText(text);
});

test("a text asked for by one person is not put in the editor of the next one", async ({ page }) => {
  const text = "DELETE FROM main.ops.readings WHERE day < ?";
  const cx = QUERIES.find((r) => r.query_id === "q_cx1");
  await page.clock.setFixedTime(new Date(NOW));
  const answers: NonNullable<Parameters<typeof stubApi>[1]> = {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_cx1": { json: { ...cx, statement_text: text } },
  };
  const stubs = await stubApi(page, answers);
  await page.route(
    (url) => url.pathname.endsWith("/tickets"),
    (route) => {
      // Somebody else signs in in another tab while the first request is on its way.
      answers["GET /api/v1/me"] = { json: { ...ME, id: "usr_ben" } };
      return route.fulfill({ status: 404, json: { error: { code: "not_found", message: "not found" } } });
    },
  );
  await page.goto("/w/acme/queries");
  await stubs.settled();
  const me = page.waitForResponse(
    async (r) => new URL(r.url()).pathname === "/api/v1/me" && (await r.text()).includes("usr_ben"),
  );
  await (await openRow(page, CX)).getByRole("button", { name: "Open in SQL" }).click();
  await me;
  await page.evaluate(() => new Promise((r) => setTimeout(r, 500)));
  await followLink(page, "/w/acme/sql");
  await expect(page.getByRole("textbox", { name: /SQL/ })).toBeVisible();
  await expect(page.getByRole("textbox", { name: /SQL/ })).not.toContainText("DELETE");
});

test("a query whose text was not kept says so, and has no way to open it", async ({ page }) => {
  const cx = QUERIES.find((r) => r.query_id === "q_cx1");
  await open(page, "/w/acme/queries", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_cx1": { json: { ...cx, statement_text: null } },
  });
  const side = await openRow(page, CX);
  await expect(side).toContainText("The text of this query was not kept.");
  await expect(side.getByRole("button", { name: "Open in SQL" })).toHaveCount(0);
});
