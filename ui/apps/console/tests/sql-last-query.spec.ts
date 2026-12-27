// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The SQL page: the person's last query, offered while the editor has run nothing.
import { expect, test } from "@playwright/test";
import { queryRow, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";
import { type Json, WS, open } from "./sql-page";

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

test("an editor that has run nothing offers the person's last query and its result", async ({ page }) => {
  const calls = await open(page, {}, lastList(lastRow()));
  const last = page.getByRole("region", { name: "Your last query here" });
  await expect(last).toContainText(LAST_TEXT);
  await expect(last).toContainText("Succeeded");
  await fitsEverywhere(page, page.locator(".sqlx-res"));
  await last.getByRole("button", { name: "Show its result" }).click();
  await expect(page.getByRole("region", { name: "Result rows" }).getByRole("row")).toHaveCount(4);
  await expect(last).toHaveCount(0);
  expect(calls.filter((c) => c.method === "POST")).toEqual([]);
});

test("a last query whose result is gone says so and still offers its text", async ({ page }) => {
  await open(page, {}, lastList(lastRow()));
  await page.route(
    (url) => url.pathname === `${WS}/statements/st-1`,
    (route) => route.fulfill({ status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } } }),
  );
  const last = page.getByRole("region", { name: "Your last query here" });
  await last.getByRole("button", { name: "Show its result" }).click();
  await expect(last.getByRole("alert")).toHaveText("Its result is no longer kept. Open its text to run it again.");
  await expect(last.getByRole("button", { name: "Show its result" })).toHaveCount(0);
  await expect(last.getByRole("button", { name: "Open its text" })).toBeEnabled();
});

test("a newer last query does not keep what the one before it answered", async ({ page }) => {
  const live = lastRow({ phase: "live", source: "other", state: "running" });
  await open(page, {}, lastList(live));
  await page.route(
    (url) => url.pathname === `${WS}/statements/st-1`,
    (route) => route.fulfill({ status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } } }),
  );
  const last = page.getByRole("region", { name: "Your last query here" });
  await last.getByRole("button", { name: "Show its result" }).click();
  await expect(last.getByRole("alert")).toBeVisible();
  // A live query is read again while it runs, so the next read brings the newer one.
  const newer = lastRow({ query_id: "q_newer", statement_id: "st-2", statement_text: "SELECT 2" });
  await page.route(
    (url) => url.pathname === `${WS}/queries`,
    (route) => route.fulfill({ json: { items: [newer], next_page_token: null } }),
  );
  await expect(last).toContainText("SELECT 2", { timeout: 20_000 });
  await expect(last.getByRole("alert")).toHaveCount(0);
  await expect(last.getByRole("button", { name: "Show its result" })).toBeEnabled();
});

test("an expired result of the last query offers its text, never a run of the masked text", async ({ page }) => {
  const calls = await open(
    page,
    {
      result: () => ({
        status: 410,
        json: { error: { code: "KRISHIV_STATEMENT_EXPIRED", message: "expired", support_id: "sup-410" } },
      }),
    },
    {
      ...lastList(lastRow()),
      [`GET ${WS}/queries/q_last`]: { status: 503, json: { error: { code: "KRISHIV_UNAVAILABLE", message: "no" } } },
    },
  );
  await page.getByRole("button", { name: "Show its result" }).click();
  await expect(page.getByRole("heading", { name: "This result has expired" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Run again" })).toHaveCount(0);
  await page.getByRole("button", { name: "Open its text" }).click();
  await expect(page.locator(".sqlx-res").getByRole("alert")).toBeVisible();
  await expect(page.getByRole("button", { name: "Open its text" })).toBeVisible();
  expect(calls.filter((c) => c.method === "POST")).toEqual([]);
});

test("the last query's text opens in the editor as its record keeps it, and does not run", async ({ page }) => {
  const calls = await open(page, {}, { ...lastList(lastRow()), [`GET ${WS}/queries/q_last`]: { json: lastRow() } });
  const last = page.getByRole("region", { name: "Your last query here" });
  await last.getByRole("button", { name: "Open its text" }).click();
  await expect(page.getByRole("textbox", { name: /SQL/ })).toContainText(LAST_TEXT);
  expect(calls.filter((c) => c.method === "POST")).toEqual([]);
});

test("without a last query, or when the history cannot be read, the empty panel stays as it is", async ({ page }) => {
  await open(page, {}, lastList());
  await expect(page.locator(".sqlx-res h2, .sqlx-res h3").first()).toBeVisible();
  await expect(page.locator(".sqlx-last")).toHaveCount(0);
  await page.route(
    (url) => url.pathname === `${WS}/queries`,
    (route) => route.fulfill({ status: 503, json: { error: { code: "KRISHIV_UNAVAILABLE", message: "no" } } }),
  );
  const answered = page.waitForResponse((r) => new URL(r.url()).pathname === `${WS}/queries`);
  await page.reload();
  await answered;
  await expect(page.locator(".sqlx-res h2, .sqlx-res h3").first()).toBeVisible();
  await expect(page.locator(".sqlx-res").getByRole("alert")).toHaveCount(0);
  await expect(page.locator(".sqlx-last")).toHaveCount(0);
});
