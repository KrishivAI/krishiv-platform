// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The SQL page: Run before the list of computes is read.
import { expect, test, type Page } from "@playwright/test";
import { COMPUTES, stubApi } from "./stubs";
import { fitsEverywhere } from "./widths";
import { WS, statements, typeSql, gate } from "./sql-page";

const EARLY = "Reading the list of computes. The query runs as soon as it is there.";

/** Opens the editor with the computes read held, types `SELECT 1` and presses Ctrl+Enter before it answers. */

async function runEarly(page: Page, answer: { status?: number; json: unknown } = { json: COMPUTES }) {
  const g = gate();
  const now = { ...answer };
  await stubApi(page);
  const calls = await statements(page, {});
  await page.route(
    (url) => url.pathname === `${WS}/computes`,
    async (route) => {
      await g.held;
      await route.fulfill({ status: now.status ?? 200, json: now.json });
    },
  );
  await page.goto("/w/acme/sql");
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toBeVisible();
  await typeSql(page, "SELECT 1");
  await page.keyboard.press("ControlOrMeta+Enter");
  await expect(page.getByText(EARLY)).toBeVisible();
  const posts = () => calls.filter((c) => c.method === "POST").map((c) => c.body?.text);
  expect(posts()).toEqual([]);
  return { ...g, posts, now };
}

test("Ctrl+Enter before the computes are read runs that text once they are", async ({ page }) => {
  const run = await runEarly(page);
  await fitsEverywhere(page, page.locator(".sqlx-res"));
  // What is typed after the key press is not what was run.
  await typeSql(page, "SELECT 2");
  run.open();
  await expect(page.getByRole("region", { name: "Result rows" })).toBeVisible();
  expect(run.posts()).toEqual(["SELECT 1"]);
});

test("an early run can be taken back", async ({ page }) => {
  const run = await runEarly(page);
  await page.getByRole("button", { name: "Do not run it" }).click();
  await expect(page.getByText(EARLY)).toHaveCount(0);
  run.open();
  await expect(page.getByRole("button", { name: "Run", exact: true })).toBeEnabled();
  expect(run.posts()).toEqual([]);
});

test("an early run without any compute is dropped, and the panel says why", async ({ page }) => {
  const run = await runEarly(page, { json: { items: [] } });
  run.open();
  await expect(page.getByRole("heading", { name: "No compute to run on" })).toBeVisible();
  expect(run.posts()).toEqual([]);
});

test("a failed read of the computes can be tried again, and the early run follows it", async ({ page }) => {
  const error = { error: { code: "KRISHIV_FORBIDDEN", message: "The computes cannot be read." } };
  const run = await runEarly(page, { status: 403, json: error });
  run.open();
  const part = page.locator(".sqlx-res");
  const retry = part.getByRole("button", { name: "Try again" });
  await expect(retry).toBeVisible();
  expect(run.posts()).toEqual([]);
  Object.assign(run.now, { status: 200, json: COMPUTES });
  await retry.click();
  await expect(page.getByRole("region", { name: "Result rows" })).toBeVisible();
  expect(run.posts()).toEqual(["SELECT 1"]);
});
