// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The SQL page: the person's own queries of the last week, under History.
import { expect, test, type Page } from "@playwright/test";
import { queryRow, type Overrides } from "./stubs";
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
    const calls = await open(page, {}, { ...lastList(lastRow()), [`GET ${WS}/queries/q_last`]: { json: lastRow() } });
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

test("text that cannot be read says so, and can be asked for again", async ({ page }) => {
  const calls = await open(
    page,
    {},
    {
      ...lastList(lastRow({ statement_id: null })),
      [`GET ${WS}/queries/q_last`]: { status: 503, json: { error: { code: "KRISHIV_UNAVAILABLE", message: "no" } } },
    },
  );
  const past = await history(page);
  await past.getByRole("button", { name: LAST_TEXT }).click();
  await past.getByRole("button", { name: "Open its text" }).click();
  await expect(past.getByRole("alert")).toHaveCount(2);
  await expect(past.getByRole("button", { name: "Open its text" })).toBeEnabled();
  expect(calls.filter((c) => c.method === "POST")).toEqual([]);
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
