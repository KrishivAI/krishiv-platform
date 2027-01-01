// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The SQL page's results: the grid, its pages, the cost, and the rows of a statement that still runs.
import { expect, test, type Page } from "@playwright/test";
import { fitsEverywhere } from "./widths";
import { statement, COLUMNS, ROWS, open, typeSql } from "./sql-page";

test("the grid holds a few rows in the page and reads the next page near the end", async ({ page }) => {
  const many = (from: number, n: number) => Array.from({ length: n }, (_, i) => [`dev-${from + i}`, "eu-west", `${i}`]);
  const calls = await open(page, {
    state: () => statement("succeeded", { row_count: 15_000, elapsed_ms: 900 }),
    result: (token) =>
      token === null
        ? { json: { columns: COLUMNS, rows: many(0, 10_000), next_page_token: "p2" } }
        : { json: { columns: COLUMNS, rows: many(10_000, 5_000) } },
  });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  const grid = page.getByRole("region", { name: "Result rows" });
  // The statement's count while more pages are to read, not the rows loaded so far.
  await expect(grid.getByRole("table")).toHaveAttribute("aria-rowcount", "15001");
  expect(await grid.locator("tbody tr:not(.pad)").count()).toBeLessThan(80);
  await grid.evaluate((el) => (el.scrollTop = el.scrollHeight));
  await expect(grid.getByRole("table")).toHaveAttribute("aria-rowcount", "15001");
  // The next page's read starts after the scroll: wait for it rather than look once.
  await expect
    .poll(() => calls.filter((c) => c.path.includes("/result")).map((c) => c.path))
    .toEqual([
      "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-1/result",
      "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-1/result?page_token=p2",
    ]);
  await grid.evaluate((el) => (el.scrollTop = el.scrollHeight));
  await expect(grid.getByRole("row").last()).toContainText("dev-14999");
});

test("a failed next page is read again only on Try again", async ({ page }) => {
  const rows = Array.from({ length: 10_000 }, (_, i) => [`dev-${i}`, "eu-west", `${i}`]);
  let failNext = true;
  const calls = await open(page, {
    state: () => statement("succeeded", { elapsed_ms: 900 }),
    result: (token) =>
      token === null
        ? { json: { columns: COLUMNS, rows, next_page_token: "p2" } }
        : failNext
          ? { status: 503, json: { error: { code: "unavailable", message: "busy", support_id: "sup-503" } } }
          : { json: { columns: COLUMNS, rows: [["dev-last", "eu-west", "1"]] } },
  });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  const grid = page.getByRole("region", { name: "Result rows" });
  // More pages and no count from the statement: the count is unknown (-1).
  await expect(grid.getByRole("table")).toHaveAttribute("aria-rowcount", "-1");
  await grid.evaluate((el) => (el.scrollTop = el.scrollHeight));
  await expect(page.getByText("The next rows could not be read.")).toBeVisible();
  await grid.evaluate((el) => (el.scrollTop = el.scrollHeight - 2000));
  await grid.evaluate((el) => (el.scrollTop = el.scrollHeight));
  await page.waitForTimeout(300);
  const nextReads = () => calls.filter((c) => c.path.includes("page_token=p2")).length;
  expect(nextReads()).toBe(1);
  failNext = false;
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(grid.getByRole("table")).toHaveAttribute("aria-rowcount", "10002");
  expect(nextReads()).toBe(2);
});

test("a finished run shows its cost under Messages", async ({ page }) => {
  await open(page, { state: () => statement("succeeded", { row_count: 3, elapsed_ms: 1400, credits: 0.0234 }) });
  await typeSql(page, "SELECT 1");
  await page.keyboard.press("ControlOrMeta+Enter");
  await expect(page.getByText("3 rows in 1.4 s")).toBeVisible();
  await page.getByRole("button", { name: "More actions: Result" }).click();
  await page.getByRole("menuitem", { name: "Messages" }).click();
  await expect(page.getByRole("region", { name: "Messages" })).toContainText("0.023 credits");
});

test("the whole result downloads as CSV or Parquet from the rows path, named after the query", async ({ page }) => {
  const calls = await open(page);
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByText("3 rows in 1.4 s")).toBeVisible();

  const csv = page.getByRole("link", { name: "CSV", exact: true });
  await expect(csv).toHaveAttribute(
    "href",
    "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-1/result?download=csv",
  );
  const [file] = await Promise.all([page.waitForEvent("download"), csv.click()]);
  expect(file.suggestedFilename()).toBe("result.csv");
  // The browser fetches a download itself (page routes do not see it); the download names its address.
  const at = new URL(file.url());
  expect(at.pathname + at.search).toBe("/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-1/result?download=csv");
  // The page's own reads stay JSON pages; the download is the browser's, not a page read into the tab.
  expect(calls.filter((c) => c.path.includes("/result") && !c.path.includes("download=")).length).toBe(1);

  await page.getByRole("button", { name: "More actions: Result" }).click();
  const other = page.getByRole("menuitem", { name: "Parquet" });
  await expect(other).toHaveAttribute(
    "href",
    "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-1/result?download=parquet",
  );
  const [parquet] = await Promise.all([page.waitForEvent("download"), other.click()]);
  await expect(other).toBeHidden();
  expect(parquet.suggestedFilename()).toBe("result.parquet");
  expect(new URL(parquet.url()).search).toBe("?download=parquet");
});

test("the finished run's line and its menu fit every screen size, light and dark", async ({ page }) => {
  test.setTimeout(90_000);
  await open(page);
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByText("3 rows in 1.4 s")).toBeVisible();
  // Not the whole result: its grid scrolls sideways inside its own region on a narrow screen.
  await fitsEverywhere(page, page.locator(".sqlx-strip"));
  await page.getByRole("button", { name: "More actions: Result" }).click();
  await fitsEverywhere(page, page.getByRole("menu"));
});

test("a result truncated at the console's hold offers download all", async ({ page }) => {
  const many = (from: number, n: number) => Array.from({ length: n }, (_, i) => [`dev-${from + i}`, "eu-west", `${i}`]);
  let read = 0;
  await open(page, {
    state: () => statement("succeeded", { row_count: 250_000, elapsed_ms: 900 }),
    result: () => {
      read += 1;
      return { json: { columns: COLUMNS, rows: many(read * 10_000, 10_000), next_page_token: `p${read + 1}` } };
    },
  });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  const grid = page.getByRole("region", { name: "Result rows" });
  await expect(grid.getByRole("table")).toBeVisible();
  // Each scroll to the end reads one more page, until the hold (10 pages) stops the reading.
  await expect(async () => {
    await grid.evaluate((el) => (el.scrollTop = el.scrollHeight));
    await expect(page.getByText(/Showing the first 100,000 rows/)).toBeVisible({ timeout: 250 });
  }).toPass();
  const all = page.getByRole("link", { name: "Download all as CSV" });
  await expect(all).toHaveAttribute(
    "href",
    "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-1/result?download=csv",
  );
  await expect(all).toHaveAttribute("download", "result.csv");
  // The compute may have let go of the first rows by now: the line says what to do then.
  await expect(page.getByText(/If the download fails, run the statement again/)).toBeVisible();
});

test("no download is offered while a statement runs, once it is cancelled, or without a result", async ({ page }) => {
  let state = statement("running");
  let columns: unknown[] = COLUMNS;
  await open(page, {
    run: () => ({ ...state, state: "running" }),
    state: () => state,
    cancel: () => (state = statement("cancelled")),
    result: () => ({ json: { columns, rows: columns.length > 0 ? ROWS : [] } }),
  });
  const download = page.locator(".sqlx-res").getByRole("link", { name: "CSV" });
  const run = page.getByRole("button", { name: "Run", exact: true });
  await run.click();
  await expect(page.getByRole("region", { name: "Result rows" }).getByText("dev-04417").first()).toBeVisible();
  await expect(download).toHaveCount(0);

  await page.getByRole("button", { name: "Cancel" }).click();
  await expect(run).toBeVisible();
  await expect(page.getByRole("region", { name: "Result rows" }).getByText("dev-04417").first()).toBeVisible();
  await expect(download).toHaveCount(0);

  // A statement such as CREATE TABLE answers a page without columns.
  columns = [];
  state = statement("succeeded", { id: "st-2", row_count: 0, elapsed_ms: 200 });
  await run.click();
  await expect(page.locator(".sqlx-strip").getByRole("status")).toBeVisible();
  await expect(download).toHaveCount(0);
});

test.describe("rows of a statement that still runs", () => {
  const some = (from: number, n: number) => Array.from({ length: n }, (_, i) => [`dev-${from + i}`, "eu-west", `${i}`]);
  const reads = (calls: { path: string; at: number }[]) => calls.filter((c) => c.path.includes("/result"));
  const pageError = (status: number, cls: string, message: string, code = "conflict") => ({
    status,
    json: { error: { code, class: cls, message, support_id: "sup-1" } },
  });
  const start = (page: Page) => page.getByRole("button", { name: "Run", exact: true }).click();
  const gridOf = (page: Page) => page.getByRole("region", { name: "Result rows" });

  test("show as they come; an empty page is asked again, paced, with the same token", async ({ page }) => {
    let ended = false;
    let empties = 0;
    const calls = await open(page, {
      state: () =>
        ended ? statement("succeeded", { row_count: 5, elapsed_ms: 9000 }) : statement("running", { stage: "Reading" }),
      result: (token) => {
        if (token === null) return { json: { columns: [], rows: [], next_page_token: "p1" } };
        if (token === "p1") return { json: { columns: COLUMNS, rows: some(0, 3), next_page_token: "p2" } };
        if (!ended) {
          empties++;
          return { json: { columns: COLUMNS, rows: [], next_page_token: "p2" } };
        }
        return { json: { columns: COLUMNS, rows: some(3, 2) } };
      },
    });
    await start(page);
    const grid = gridOf(page);
    await expect(grid.getByRole("row")).toHaveCount(4);
    await expect(grid.getByRole("table")).toHaveAttribute("aria-rowcount", "-1");
    await expect(page.getByText("These are the rows so far. More are read as you scroll.")).toBeVisible();
    await expect(page.getByRole("button", { name: "Cancel", exact: true })).toBeVisible();
    await expect.poll(() => empties).toBeGreaterThanOrEqual(2);
    const at = reads(calls)
      .filter((c) => c.path.endsWith("page_token=p2"))
      .map((c) => c.at);
    expect((at[1] ?? 0) - (at[0] ?? 0)).toBeGreaterThan(900);

    // The grid is the same element through the end of the run: it keeps the focus.
    await grid.focus();
    ended = true;
    await expect(page.getByText("5 rows in 9 s")).toBeVisible();
    await expect(grid.getByRole("row")).toHaveCount(6);
    await expect(grid).toBeFocused();
  });

  test("a statement that fails while it is read shows its own error", async ({ page }) => {
    let failed = false;
    await open(page, {
      state: () =>
        failed
          ? statement("failed", { error: { class: "DIVIDE_BY_ZERO", sqlstate: "22012", message: "Division by zero." } })
          : statement("running"),
      result: (token) => {
        if (token === null) return { json: { columns: COLUMNS, rows: some(0, 3), next_page_token: "p1" } };
        failed = true;
        return pageError(409, "DIVIDE_BY_ZERO", "Division by zero.");
      },
    });
    await start(page);
    await expect(page.getByRole("alert").getByRole("heading", { name: "Division by zero", exact: true })).toBeVisible();
    await expect(page.getByText("The next rows could not be read.")).toHaveCount(0);
    await expect(gridOf(page)).toHaveCount(0);
  });

  test("the rows so far and the pages that are gone fit every screen, light and dark", async ({ page }) => {
    test.setTimeout(90_000);
    let gone = false;
    // One column: a wider table scrolls inside its own box, which the check would call off-screen.
    const columns = COLUMNS.slice(0, 1);
    const rows = some(0, 3).map((r) => r.slice(0, 1));
    await open(page, {
      state: () => statement("running", { stage: "Reading" }),
      result: (token) => {
        if (gone) return pageError(409, "KRISHIV_STATEMENT_PAGE_GONE", "gone");
        return token === null
          ? { json: { columns, rows, next_page_token: "p1" } }
          : { json: { columns, rows: [], next_page_token: "p1" } };
      },
    });
    await start(page);
    const part = page.locator(".sqlx-res");
    await expect(page.getByText("These are the rows so far. More are read as you scroll.")).toBeVisible();
    await fitsEverywhere(page, part);
    gone = true;
    await expect(page.getByRole("alert")).toContainText("The compute no longer holds the next rows.");
    await fitsEverywhere(page, part);
  });

  test("rows the compute no longer holds: the rows read stay, with Run again once it ended", async ({ page }) => {
    let ended = false;
    const calls = await open(page, {
      state: () => (ended ? statement("succeeded", { row_count: 9, elapsed_ms: 900 }) : statement("running")),
      result: (token) =>
        token === null
          ? { json: { columns: COLUMNS, rows: some(0, 3), next_page_token: "p1" } }
          : pageError(409, "KRISHIV_STATEMENT_PAGE_GONE", "gone"),
    });
    await start(page);
    await expect(page.getByRole("alert")).toContainText("The compute no longer holds the next rows.");
    await expect(gridOf(page).getByRole("row")).toHaveCount(4);
    const again = page.getByRole("button", { name: "Run again" });
    await expect(again).toBeDisabled();
    ended = true;
    await again.click();
    await expect.poll(() => calls.filter((c) => c.method === "POST").length).toBe(2);
  });

  test("a type the console cannot show: the server's sentence, and no retry", async ({ page }) => {
    const calls = await open(page, {
      state: () => statement("running"),
      result: () => pageError(422, "KRISHIV_STATEMENT_TYPE_NOT_SHOWN", "Cast column v to string.", "invalid"),
    });
    await start(page);
    await expect(
      page.getByRole("alert").getByRole("heading", { name: "Cast column v to string", exact: true }),
    ).toBeVisible();
    await expect(page.getByRole("button", { name: "Try again" })).toHaveCount(0);
    await page.waitForTimeout(1500);
    expect(reads(calls)).toHaveLength(1);
  });

  test("a cancelled statement keeps the rows already read", async ({ page }) => {
    let cancelled = false;
    const calls = await open(page, {
      state: () => statement(cancelled ? "cancelled" : "running"),
      cancel: () => {
        cancelled = true;
        return statement("cancelled");
      },
      result: (token) => ({
        json: { columns: COLUMNS, rows: token === null ? some(0, 3) : [], next_page_token: "p1" },
      }),
    });
    await start(page);
    await expect(gridOf(page).getByRole("row")).toHaveCount(4);
    await page.getByRole("button", { name: "Cancel", exact: true }).click();
    await expect(page.locator(".sqlx-strip").getByRole("status")).toHaveText("Cancelled");
    await expect(gridOf(page).getByRole("row")).toHaveCount(4);
    await expect(gridOf(page).getByRole("table")).toHaveAttribute("aria-rowcount", "4");
    const before = reads(calls).length;
    await page.waitForTimeout(1500);
    expect(reads(calls).length - before).toBeLessThanOrEqual(1);
  });
});
