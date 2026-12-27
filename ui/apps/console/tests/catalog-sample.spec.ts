// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A table's Sample data tab.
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

  const sampleTab = (page: Page) => tab(page, "Sample data").click();

  test("Sample: the compute comes first; nothing runs until asked, then LIMIT 100 on the person's compute", async ({
    page,
  }) => {
    const stubs = await open(page, ORDER_PAGE, SAMPLE);
    await sampleTab(page);
    const panel = shownPart(page);
    await expect(panel.getByText("SELECT * FROM main.sales.`order` LIMIT 100")).toBeVisible();
    await expect(panel.getByText("Runs on default. No estimate of what it reads.")).toBeVisible();
    expect(stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements")).toHaveLength(0);
    await panel.getByRole("button", { name: "Run sample" }).click();
    const grid = panel.getByRole("table", { name: "Sample data" });
    await expect(grid.getByRole("row")).toHaveCount(3);
    await expect(grid.getByRole("row").nth(1)).toContainText("9223372036854775807");
    await expect(grid.getByRole("row").nth(2)).toContainText("NULL");
    await expect(panel.getByText("2 rows · 0.012 credits")).toBeVisible();
    const runs = stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements");
    expect(runs.map((s) => s.request.postDataJSON() as unknown)).toEqual([
      { text: "SELECT * FROM main.sales.`order` LIMIT 100", compute: "default", wait_timeout: 0 },
    ]);
  });

  test("Sample: on a stopped compute the button says it starts it first", async ({ page }) => {
    const stopped = COMPUTES.items.filter((c) => c.name === "default").map((c) => ({ ...c, state: "stopped" }));
    await open(page, ORDER_PAGE, {
      ...SAMPLE,
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes": { json: { items: stopped } },
    });
    await sampleTab(page);
    const panel = shownPart(page);
    await expect(
      panel.getByText("default is stopped. Sampling starts it first, and it is billed while it runs."),
    ).toBeVisible();
    await expect(panel.getByRole("button", { name: "Start default and sample" })).toBeVisible();
  });

  test("Sample: a failed run shows the engine's sentence", async ({ page }) => {
    await open(page, ORDER_PAGE, {
      ...SAMPLE,
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-9": {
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
    await sampleTab(page);
    await page.getByRole("button", { name: "Run sample" }).click();
    await expect(page.getByRole("alert")).toHaveText("The table main.sales.order cannot be found.");
  });
});
