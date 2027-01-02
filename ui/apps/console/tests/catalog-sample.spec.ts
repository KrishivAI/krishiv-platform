// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A table's Data tab.
import { expect, test, type Page } from "@playwright/test";
import { CAPABILITIES, COMPUTES, followLink, NOW } from "./stubs";
import { refusal, open, tab, shownPart, ORDER_PAGE, LOOKUP } from "./catalog-page";
import { gate } from "./sql-page";

test.describe("Catalog explorer and object pages", () => {
  const API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
  const RUN = { id: "st-9", state: "running", compute: "default", submitted_at: NOW };

  const SAMPLE = {
    ...LOOKUP,
    [`POST ${API}/statements`]: { json: RUN },
    [`GET ${API}/statements/st-9`]: {
      json: { ...RUN, state: "succeeded", row_count: 2, credits: 0.0123 },
    },
    [`GET ${API}/statements/st-9/result`]: {
      json: {
        columns: [
          { name: "order_id", type: "bigint" },
          { name: "note", type: "string" },
        ],
        rows: [
          ["9223372036854775807", "first"],
          ["2", null],
        ],
      },
    },
  };

  type Stubs = Awaited<ReturnType<typeof open>>;
  const runs = (stubs: Stubs) =>
    stubs.sent
      .filter((s) => s.method === "POST" && s.path === `${API}/statements`)
      .map((s) => s.request.postDataJSON() as unknown);
  const ASKED = { text: "SELECT * FROM main.sales.`order` LIMIT 100", compute: "default", wait_timeout: 0 };
  const dataTab = (page: Page) => tab(page, "Data").click();

  test("Data: on a running compute the first rows are read at once, one run for the page", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, SAMPLE);
    expect(runs(stubs)).toEqual([]);
    await dataTab(page);
    const panel = shownPart(page);
    const grid = panel.getByRole("table", { name: "Data" });
    await expect(grid.getByRole("row")).toHaveCount(3);
    await expect(grid.getByRole("row").nth(1)).toContainText("9223372036854775807");
    await expect(grid.getByRole("row").nth(2)).toContainText("NULL");
    await expect(panel.getByText("2 rows · 0.012 credits")).toBeVisible();
    expect(runs(stubs)).toEqual([ASKED]);
    // Leaving the tab and coming back shows the same rows; another run is asked for.
    await tab(page, "Columns").click();
    await dataTab(page);
    await expect(grid.getByRole("row")).toHaveCount(3);
    expect(runs(stubs)).toEqual([ASKED]);
    await panel.getByRole("button", { name: "Read again" }).click();
    await expect.poll(() => runs(stubs)).toEqual([ASKED, ASKED]);
  });

  test("Data: Cancel waits until the new run is there, and never stops the one before", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, SAMPLE);
    await dataTab(page);
    const panel = shownPart(page);
    await expect(panel.getByRole("table", { name: "Data" })).toBeVisible();
    const g = gate();
    await page.route(
      (url) => url.pathname === `${API}/statements`,
      async (route) => {
        await g.held;
        return route.fallback();
      },
    );
    await panel.getByRole("button", { name: "Read again" }).click();
    await expect(panel.getByRole("button", { name: "Cancel" })).toBeDisabled();
    g.open();
    await expect(panel.getByRole("table", { name: "Data" })).toBeVisible();
    expect(stubs.sent.filter((s) => s.path.endsWith(":cancel"))).toEqual([]);
  });

  test("Data: a stopped compute is started only when asked, and it says what that costs", async ({ page }) => {
    const stopped = COMPUTES.items.filter((c) => c.name === "default").map((c) => ({ ...c, state: "stopped" }));
    const stubs = await open(page, ORDER_PAGE, { ...SAMPLE, [`GET ${API}/computes`]: { json: { items: stopped } } });
    await dataTab(page);
    const panel = shownPart(page);
    await expect(
      panel.getByText("default is stopped. Showing the rows starts it, and it is billed while it runs."),
    ).toBeVisible();
    await stubs.settled();
    expect(runs(stubs)).toEqual([]);
    await panel.getByRole("button", { name: "Start default and show the rows" }).click();
    await expect(panel.getByRole("table", { name: "Data" })).toBeVisible();
    expect(runs(stubs)).toEqual([ASKED]);
  });

  test("Data: a compute that stopped since the page read it is not started by opening the tab", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, SAMPLE);
    // The page knows it as running: then it stops, and the tab opens.
    await dataTab(page);
    await expect(shownPart(page).getByRole("table", { name: "Data" })).toBeVisible();
    expect(runs(stubs)).toHaveLength(1);
    const stopped = COMPUTES.items.filter((c) => c.name === "default").map((c) => ({ ...c, state: "stopped" }));
    await page.route(
      (url) => url.pathname === `${API}/computes`,
      (route) => route.fulfill({ json: { items: stopped } }),
    );
    await followLink(page, "/w/acme/catalog");
    await followLink(page, ORDER_PAGE);
    await dataTab(page);
    await expect(shownPart(page).getByRole("button", { name: "Start default and show the rows" })).toBeVisible();
    expect(runs(stubs)).toHaveLength(1);
  });

  test("Data: after a failed read of the computes, Try again does not start one that stopped", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, SAMPLE);
    const stopped = COMPUTES.items.filter((c) => c.name === "default").map((c) => ({ ...c, state: "stopped" }));
    let fails = true;
    await page.route(
      (url) => url.pathname === `${API}/computes`,
      (route) =>
        fails
          ? route.fulfill({ status: 400, json: { error: { code: "invalid", message: "The computes did not load." } } })
          : route.fulfill({ json: { items: stopped } }),
    );
    await dataTab(page);
    const panel = shownPart(page);
    const retry = panel.getByRole("button", { name: "Try again" });
    await expect(retry).toBeVisible();
    fails = false;
    await retry.click();
    await expect(panel.getByRole("button", { name: "Start default and show the rows" })).toBeVisible();
    await expect(retry).toHaveCount(0);
    expect(runs(stubs)).toEqual([]);
  });

  test("Data: a tab closed while its run is being sent joins that run when it opens again", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, SAMPLE);
    const { held, open: answer } = gate();
    let sent = 0;
    await page.route(
      (url) => url.pathname === `${API}/statements`,
      async (route) => {
        sent++;
        await held;
        return route.fulfill({ json: RUN });
      },
    );
    await dataTab(page);
    await expect.poll(() => sent).toBe(1);
    await tab(page, "Columns").click();
    await dataTab(page);
    await expect(shownPart(page).getByRole("status")).toBeVisible();
    await tab(page, "Columns").click();
    // Its answer comes while the tab is closed: the page keeps it.
    const answered = page.waitForResponse((r) => r.url().endsWith("/statements"));
    answer();
    await answered;
    await dataTab(page);
    await expect(shownPart(page).getByRole("table", { name: "Data" })).toBeVisible();
    await stubs.settled();
    expect(sent).toBe(1);
  });

  test("Data: Read again asks before it starts a compute that stopped, and keeps the rows", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, SAMPLE);
    await dataTab(page);
    const panel = shownPart(page);
    const grid = panel.getByRole("table", { name: "Data" });
    await expect(grid).toBeVisible();
    const stopped = COMPUTES.items.filter((c) => c.name === "default").map((c) => ({ ...c, state: "stopped" }));
    await page.route(
      (url) => url.pathname === `${API}/computes`,
      (route) => route.fulfill({ json: { items: stopped } }),
    );
    await panel.getByRole("button", { name: "Read again" }).click();
    const start = panel.getByRole("button", { name: "Start default and show the rows" });
    await expect(start).toBeVisible();
    await expect(grid).toBeVisible();
    await expect(panel.getByRole("button", { name: "Read again" })).toHaveCount(0);
    expect(runs(stubs)).toEqual([ASKED]);
    await start.click();
    await expect.poll(() => runs(stubs)).toEqual([ASKED, ASKED]);
    await expect(start).toHaveCount(0);
  });

  test("Data: a run whose state cannot be read says so and can be read again", async ({ page }) => {
    const again = { ...RUN, id: "st-10" };
    const stubs = await open(page, ORDER_PAGE, {
      ...SAMPLE,
      [`GET ${API}/statements/st-10`]: SAMPLE[`GET ${API}/statements/st-9`],
      [`GET ${API}/statements/st-10/result`]: SAMPLE[`GET ${API}/statements/st-9/result`],
    });
    let status = 400;
    let sent = 0;
    await page.route(
      (url) => url.pathname === `${API}/statements/st-9`,
      (route) => route.fulfill({ status, json: { error: { code: "invalid", message: "It did not load." } } }),
    );
    await page.route(
      (url) => url.pathname === `${API}/statements`,
      (route) => route.fulfill({ json: sent++ === 0 ? RUN : again }),
    );
    await dataTab(page);
    const panel = shownPart(page);
    const retry = panel.getByRole("button", { name: "Try again" });
    await expect(retry).toBeVisible();
    // The server no longer knows the run: then only a new one helps.
    status = 404;
    const read = page.waitForResponse((r) => r.url().endsWith("/statements/st-9") && r.status() === 404);
    await retry.click();
    await read;
    await stubs.settled();
    expect(sent).toBe(1);
    await retry.click();
    await expect(panel.getByRole("table", { name: "Data" })).toBeVisible();
    expect(sent).toBe(2);
  });

  for (const [status, gone] of [
    [410, "KRISHIV_RESULT_EXPIRED"],
    [409, "KRISHIV_STATEMENT_PAGE_GONE"],
  ] as const)
    test(`Data: rows that are no longer kept are read by a new run (${gone})`, async ({ page }) => {
      const stubs = await open(page, ORDER_PAGE, {
        ...SAMPLE,
        [`GET ${API}/statements/st-10`]: SAMPLE[`GET ${API}/statements/st-9`],
        [`GET ${API}/statements/st-10/result`]: SAMPLE[`GET ${API}/statements/st-9/result`],
        [`GET ${API}/statements/st-9/result`]: refusal(status, status === 410 ? gone : "conflict", gone),
      });
      let sent = 0;
      await page.route(
        (url) => url.pathname === `${API}/statements`,
        (route) => route.fulfill({ json: sent++ === 0 ? RUN : { ...RUN, id: "st-10" } }),
      );
      await dataTab(page);
      const panel = shownPart(page);
      await panel.getByRole("button", { name: "Try again" }).click();
      await expect(panel.getByRole("table", { name: "Data" })).toBeVisible();
      expect(sent).toBe(2);
      await stubs.settled();
    });

  test("Data: a failed run shows the engine's sentence, and runs again only when asked", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, {
      ...SAMPLE,
      [`GET ${API}/statements/st-9`]: {
        json: {
          ...RUN,
          state: "failed",
          error: {
            class: "TABLE_OR_VIEW_NOT_FOUND",
            sqlstate: "42P01",
            message: "The table main.sales.order cannot be found.",
          },
        },
      },
    });
    await dataTab(page);
    await expect(page.getByRole("alert")).toHaveText("The table main.sales.order cannot be found.");
    await stubs.settled();
    expect(runs(stubs)).toEqual([ASKED]);
    await expect(page.getByRole("button", { name: "Read again" })).toBeVisible();
  });

  test("Data: a query that could not be cancelled is said to run on", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, {
      ...SAMPLE,
      [`GET ${API}/statements/st-9`]: { json: RUN },
      [`POST ${API}/statements/st-9:cancel`]: {
        status: 503,
        json: { error: { code: "KRISHIV_UNAVAILABLE", message: "no" } },
      },
    });
    await dataTab(page);
    const panel = shownPart(page);
    await panel.getByRole("button", { name: "Cancel" }).click();
    await expect(panel.getByRole("alert")).toHaveText("The query could not be cancelled and still runs. Try again.");
    await expect(panel.getByRole("button", { name: "Cancel" })).toBeEnabled();
    expect(runs(stubs)).toEqual([ASKED]);
    // The run ends after all. While the next one is sent, the old failure is not said of it.
    await page.route(
      (url) => url.pathname === `${API}/statements/st-9`,
      (route) => route.fulfill({ json: SAMPLE[`GET ${API}/statements/st-9`].json }),
    );
    await expect(panel.getByRole("table", { name: "Data" })).toBeVisible({ timeout: 10_000 });
    const g = gate();
    await page.route(
      (url) => url.pathname === `${API}/statements`,
      async (route) => {
        await g.held;
        return route.fallback();
      },
    );
    await panel.getByRole("button", { name: "Read again" }).click();
    await expect(panel.getByRole("button", { name: "Cancel" })).toBeDisabled();
    await expect(panel.getByRole("alert")).toHaveCount(0);
    g.open();
    await expect(panel.getByRole("table", { name: "Data" })).toBeVisible();
  });

  for (const admin of [true, false]) {
    test(`Data: ${admin ? "an admin" : "a person"} who may not read the rows is told what helps`, async ({ page }) => {
      const pages = CAPABILITIES.pages.filter((p) => admin || p !== "access");
      const stubs = await open(page, ORDER_PAGE, {
        ...SAMPLE,
        [`POST ${API}/access:explain`]: { json: { allowed: false, chain: [] } },
        [`GET ${API}/me/capabilities`]: { json: { ...CAPABILITIES, pages } },
      });
      await dataTab(page);
      const panel = shownPart(page);
      await expect(panel.getByRole("heading", { name: "You can see this table, but not its rows" })).toBeVisible();
      const give = panel.getByRole("link", { name: "Open Access" });
      if (admin) {
        await expect(panel).toContainText('You can give yourself "Can view".');
        await give.click();
        await expect(tab(page, "Access")).toHaveAttribute("aria-current", "page");
      } else {
        await expect(panel).toContainText("Ask its owner for access to the data.");
        await expect(give).toHaveCount(0);
      }
      expect(runs(stubs)).toEqual([]);
    });
  }
});
