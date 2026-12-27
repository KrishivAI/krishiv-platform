// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A part of a catalog page whose code does not load.
import { expect, test } from "@playwright/test";
import { NOT_LOADED, refuseNewChunks } from "./chunks";
import { OBJECT_ORDER } from "./stubs";
import { open, tab, shownPart } from "./catalog-page";

test.describe("a part whose code does not load", () => {
  test("a table's tab says so in its place, without reloading the page, and offers a reload", async ({ page }) => {
    const chunks = await refuseNewChunks(page);
    await open(page, "/w/acme/catalog/main/sales/order", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": {
        json: { items: [{ id: "tbl_order", kind: "table", full_name: "main.sales.order" }] },
      },
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_order": { json: OBJECT_ORDER },
    });
    await expect(tab(page, "Permissions")).toBeVisible();
    chunks.failing = true;
    await tab(page, "Permissions").click();
    await expect(shownPart(page).getByRole("heading", NOT_LOADED)).toBeVisible();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("order");
    expect(chunks.refused).toBeGreaterThan(0);
    chunks.failing = false;
    await shownPart(page).getByRole("button", { name: "Reload" }).click();
    await expect(tab(page, "Permissions")).toBeVisible();
    await expect(page.getByRole("heading", NOT_LOADED)).toHaveCount(0);
  });
});
