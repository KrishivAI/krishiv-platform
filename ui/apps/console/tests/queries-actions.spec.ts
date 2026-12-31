// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What a person does with a query of the list: cancel it, run it again.
import { expect, test, type Page } from "@playwright/test";
import { followLink, ME, NOW, QUERIES, stubApi } from "./stubs";
import { open, listCalls } from "./queries-page";
import { fitsEverywhere } from "./widths";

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

test("a query's tag shows in the list and on its page, and the longest one fits every screen", async ({ page }) => {
  const cx = QUERIES.find((r) => r.query_id === "q_cx1");
  // The longest a tag can be, with no place to break at.
  const tag = "nightly_".repeat(16);
  const tagged = { ...cx, query_tag: tag };
  const running = { ...QUERIES.find((r) => r.query_id === "q_run1"), query_tag: tag };
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page, {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries": {
      json: { items: [running, tagged], next_page_token: null },
    },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_cx1": { json: tagged },
  });
  await page.goto("/w/acme/queries");
  // The running one in the live list, the finished one in the table.
  await expect(page.getByText(`Tag: ${tag}`)).toHaveCount(2);
  await fitsEverywhere(page, page.locator(".k-page"));
  await page.goto("/w/acme/queries/q_cx1");
  await expect(page.getByText(`Tag: ${tag}`)).toBeVisible();
  await fitsEverywhere(page, page.locator(".k-page"));
});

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
  await page.getByRole("button", { name: /^Run again: open the query SELECT \* FROM samples\.orders_10gb/ }).click();
  await me;
  await page.evaluate(() => new Promise((r) => setTimeout(r, 500)));
  await followLink(page, "/w/acme/sql");
  await expect(page.getByRole("textbox", { name: /SQL/ })).toBeVisible();
  await expect(page.getByRole("textbox", { name: /SQL/ })).not.toContainText("DELETE");
});

test("a record with no text cannot run again, and says so in words", async ({ page }) => {
  const cx = QUERIES.find((r) => r.query_id === "q_cx1");
  await open(page, "/w/acme/queries", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_cx1": { json: { ...cx, statement_text: null } },
  });
  await page.getByRole("button", { name: /^Run again: open the query SELECT \* FROM samples\.orders_10gb/ }).click();
  await expect(page.getByText("Could not open the query in the SQL editor. Its record holds no text.")).toBeVisible();
});
