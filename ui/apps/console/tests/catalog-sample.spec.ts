// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A table's Data tab.
import { expect, test, type Page } from "@playwright/test";
import { COMPUTES, NOW } from "./stubs";
import { open, tab, shownPart, ORDER_PAGE, LOOKUP } from "./catalog-page";

test.describe("Catalog explorer and object pages", () => {
  const RUN = { id: "st-9", state: "running", compute: "default", submitted_at: NOW };

  const SAMPLE = {
    ...LOOKUP,
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements": { json: RUN },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-9": {
      json: { ...RUN, state: "succeeded", row_count: 2, credits: 0.0123 },
    },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-9/result": {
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

  const API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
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
});
