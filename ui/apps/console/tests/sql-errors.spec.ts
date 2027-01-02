// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The SQL page: an engine error, the line it marks, and an expired result.
import { expect, test } from "@playwright/test";
import { COMPUTES, nextPoll, runningClock } from "./stubs";
import { statement, type Script, open, typeSql, WS } from "./sql-page";
import { fitsEverywhere } from "./widths";

test("an engine error says what and where, marks the line, and keeps its class and SQLSTATE for support", async ({
  page,
}) => {
  await open(page, {
    state: () =>
      statement("failed", {
        error: {
          code: "KRISHIV_STATEMENT_FAILED",
          class: "UNRESOLVED_COLUMN.WITH_SUGGESTION",
          sqlstate: "42703",
          message: "A column with name `rgn` cannot be resolved.",
          support_id: "sup-42",
          // Line 2, column 8 of the text below, as 0-based UTF-8 bytes (`stop` included).
          position: { start: 14, stop: 16 },
        },
      }),
  });
  await typeSql(page, "SELECT\n  device_rgn\nFROM samples.fleet.devices");
  await page.keyboard.press("ControlOrMeta+Enter");
  const alert = page.getByRole("alert");
  await expect(alert.getByRole("heading")).toHaveText("A column with name `rgn` cannot be resolved");
  await expect(alert).toContainText("UNRESOLVED_COLUMN.WITH_SUGGESTION");
  await expect(alert).toContainText("42703");
  await expect(alert).toContainText("sup-42");
  await expect(alert).toContainText("Correct the statement: check the spelling");
  await expect(alert).toContainText("Line 2.");
  await expect(alert.getByText("sup-42")).toBeHidden();
  await alert.getByText("Details for support").click();
  await expect(alert.getByText("sup-42")).toBeVisible();
  await expect(alert.getByText("Line 2, column 8")).toBeVisible();
  await expect(page.locator(".cm-line.cm-k-error")).toHaveText("  device_rgn");
  await page.getByRole("button", { name: "Go to line 2" }).click();
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toBeFocused();
  // The text stays as it was; the next edit clears the mark.
  await page.keyboard.type("x");
  await expect(page.locator(".cm-k-error")).toHaveCount(0);
});

test("the server's own hint replaces the class hint, and a class without advice shows none", async ({ page }) => {
  const script: Script = {
    state: () =>
      statement("failed", {
        error: {
          code: "KRISHIV_STATEMENT_FAILED",
          class: "UNRESOLVED_COLUMN.WITH_SUGGESTION",
          message: "A column with name `rgn` cannot be resolved.",
          hint: "Did you mean region?",
        },
      }),
  };
  await open(page, script);
  await typeSql(page, "SELECT rgn");
  await page.keyboard.press("ControlOrMeta+Enter");
  const alert = page.getByRole("alert");
  await expect(alert).toContainText("Did you mean region?");
  await expect(alert).not.toContainText("Correct the statement");
  script.state = () =>
    statement("failed", {
      error: { code: "KRISHIV_STATEMENT_FAILED", class: "SOMETHING_NEW", message: "Something else went wrong." },
    });
  await page.keyboard.press("ControlOrMeta+Enter");
  await expect(alert).toContainText("Something else went wrong");
  await expect(alert.locator("p.muted")).toHaveCount(0);
});

test("names the engine suggests become one question, without the general advice", async ({ page }) => {
  await open(page, {
    state: () =>
      statement("failed", {
        error: {
          code: "KRISHIV_STATEMENT_FAILED",
          class: "UNRESOLVED_COLUMN.WITH_SUGGESTION",
          sqlstate: "42703",
          message:
            "A column, variable, or function parameter with name `device` cannot be resolved. Did you mean one of the following? [`device_id`, `seen_at`].",
          position: { start: 7, stop: 12 },
        },
      }),
  });
  await typeSql(page, "SELECT device FROM samples.fleet.devices");
  await page.keyboard.press("ControlOrMeta+Enter");
  const alert = page.getByRole("alert");
  await expect(alert.getByRole("heading")).toHaveText(
    "A column, variable, or function parameter with name `device` cannot be resolved",
  );
  await expect(alert).toContainText("Line 1. Did you mean device_id or seen_at?");
  await expect(alert).not.toContainText("Correct the statement");
  await fitsEverywhere(page, alert);
});

test("a division by zero is corrected from the page: the text changes as one step and runs again", async ({ page }) => {
  const script: Script = {
    state: () =>
      statement("failed", {
        error: {
          code: "KRISHIV_STATEMENT_FAILED",
          class: "DIVIDE_BY_ZERO",
          sqlstate: "22012",
          message: "Division by zero. Use `try_divide` to tolerate divisor being 0.",
          position: { start: 17, stop: 27 },
        },
      }),
  };
  const calls = await open(page, script);
  await typeSql(page, "SELECT id,\n  sum(price / qty) AS paid\nFROM trades");
  await page.keyboard.press("ControlOrMeta+Enter");
  const alert = page.getByRole("alert");
  await expect(alert.getByRole("heading")).toHaveText("Division by zero");
  await expect(alert).toContainText("Line 2. try_divide gives an empty value instead.");
  await expect(page.locator(".cm-line.cm-k-error")).toHaveText("  sum(price / qty) AS paid");
  // One button that helps, not two.
  await expect(alert.getByRole("button")).toHaveText(["Use try_divide"]);
  await alert.getByRole("button", { name: "Use try_divide" }).click();
  const editor = page.getByRole("textbox", { name: "SQL statement" });
  await expect(editor).toBeFocused();
  await expect(page.locator(".cm-line").nth(1)).toHaveText("  sum(try_divide(price, qty)) AS paid");
  await expect(page.locator(".cm-k-error")).toHaveCount(0);
  await expect(alert.getByRole("button")).toHaveCount(0);
  script.state = () => statement("succeeded");
  await page.keyboard.press("ControlOrMeta+Enter");
  await expect.poll(() => calls.filter((c) => c.method === "POST").length).toBe(2);
  expect(calls.filter((c) => c.method === "POST")[1]?.body?.text).toContain("sum(try_divide(price, qty))");
  await page.keyboard.press("ControlOrMeta+z");
  await expect(page.locator(".cm-line").nth(1)).toHaveText("  sum(price / qty) AS paid");
});

const FAILED_AT_2_8 = () =>
  statement("failed", {
    error: {
      code: "KRISHIV_STATEMENT_FAILED",
      class: "UNRESOLVED_COLUMN.WITH_SUGGESTION",
      sqlstate: "42703",
      message: "A column with name `rgn` cannot be resolved.",
      position: { start: 14, stop: 16 },
    },
  });

test("a run that fails after the text was edited says where, but marks nothing in the changed text", async ({
  page,
}) => {
  const script: Script = { state: () => statement("running") };
  await open(page, script);
  await typeSql(page, "SELECT\n  device_rgn\nFROM samples.fleet.devices");
  await page.keyboard.press("ControlOrMeta+Enter");
  await expect(page.getByRole("button", { name: "Cancel" })).toBeEnabled();
  // A line above the failing one: line 2 of the text that ran is line 3 now.
  await page.keyboard.press("ControlOrMeta+Home");
  await page.keyboard.insertText("-- note\n");
  script.state = FAILED_AT_2_8;
  await expect(page.getByRole("alert")).toContainText("Line 2.", { timeout: 10_000 });
  await expect(page.locator(".cm-k-error")).toHaveCount(0);
  await expect(page.getByRole("button", { name: /^Go to line/ })).toHaveCount(0);
});

test("an edit after a failed run takes Go to line away; the details stay", async ({ page }) => {
  await open(page, { state: FAILED_AT_2_8 });
  await typeSql(page, "SELECT\n  device_rgn\nFROM samples.fleet.devices");
  await page.keyboard.press("ControlOrMeta+Enter");
  const go = page.getByRole("button", { name: "Go to line 2" });
  await expect(go).toBeVisible();
  await page.getByRole("textbox", { name: "SQL statement" }).click();
  await page.keyboard.press("ControlOrMeta+Home");
  await page.keyboard.insertText("-- note\n");
  await expect(go).toHaveCount(0);
  await expect(page.getByRole("alert")).toContainText("Line 2.");
});

test("an expired result says so and runs again", async ({ page }) => {
  const calls = await open(page, {
    result: () => ({
      status: 410,
      json: { error: { code: "KRISHIV_STATEMENT_EXPIRED", message: "expired", support_id: "sup-410" } },
    }),
  });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByRole("heading", { name: "This result has expired" })).toBeVisible();
  // Run again sends the statement that expired, not what the editor holds now.
  await typeSql(page, "SELECT 'something else'");
  await page.getByRole("button", { name: "Run again" }).click();
  await expect.poll(() => calls.filter((c) => c.method === "POST").length).toBe(2);
  const posts = calls.filter((c) => c.method === "POST");
  expect(posts[1]?.body?.text).toBe(posts[0]?.body?.text);
  expect(posts[1]?.body?.text).not.toBe("SELECT 'something else'");
});

test("a result whose compute was stopped says that, not that an hour has passed", async ({ page }) => {
  const items = COMPUTES.items.map((c) => (c.name === "default" ? { ...c, state: "stopped" } : c));
  const entry = { json: COMPUTES as unknown };
  await runningClock(page);
  await open(
    page,
    {
      result: () => {
        entry.json = { ...COMPUTES, items };
        return { status: 410, json: { error: { code: "KRISHIV_STATEMENT_EXPIRED", message: "expired" } } };
      },
    },
    { [`GET ${WS}/computes`]: entry },
  );
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(
    page.getByText("A result is kept for an hour after its last page was read, and only while its compute runs."),
  ).toBeVisible();
  // The list of computes is read again when the page is.
  await nextPoll(page);
  await expect(page.getByRole("heading", { name: "The compute no longer holds these rows" })).toBeVisible();
  await expect(page.getByText("It was stopped, and a stopped compute keeps no results.")).toBeVisible();
});

test("a compute that is gone since the page read it: the page says so and reads the list again", async ({ page }) => {
  const entry = { json: COMPUTES as unknown };
  const calls = await open(
    page,
    {
      refuse: {
        status: 404,
        json: { error: { code: "not_found", message: "not found" } },
      },
    },
    { [`GET ${WS}/computes`]: entry },
  );
  const bar = page.getByRole("toolbar", { name: "Query actions" });
  await expect(bar.getByRole("button", { name: /default/ })).toBeVisible();
  entry.json = { ...COMPUTES, items: COMPUTES.items.filter((c) => c.name !== "default") };
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByRole("alert")).toHaveText(
    "This compute is no longer there, or you can no longer use it. Choose another one.",
  );
  await expect(bar.getByRole("button", { name: /default/ })).toHaveCount(0);
  expect(calls.filter((c) => c.method === "POST")).toHaveLength(1);
  // On a phone the message has the choice right below it.
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(page.locator(".sqlx-strip")).toContainText("Runs on");
  await expect(page.locator(".sqlx-strip").getByRole("button")).toBeVisible();
});

/** A promise the test settles: `open()` lets a held call answer. */
