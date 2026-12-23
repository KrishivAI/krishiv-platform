// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A table's page while this release's server does not answer lineage (`LINEAGE_SERVED` false, LI-1c): no Lineage tab,
// no Rename and no Drop, and its address opens the page as before with no request for lineage. When the handlers are
// mounted this file is skipped and `lineage.spec.ts` runs instead.
import { expect, test } from "@playwright/test";
import { LINEAGE_SERVED } from "../src/lib/catalog/served";
import { NOW, stubApi } from "./stubs";
import { LINEAGE_PATH, lineagePage } from "./stubs-lineage";

test.skip(LINEAGE_SERVED, "the lineage routes are served");

test("a table's page shows nothing of lineage and asks for none", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, lineagePage());
  await page.goto(LINEAGE_PATH);
  await stubs.settled();
  await expect(page.getByRole("tab", { name: "Columns" })).toHaveAttribute("aria-selected", "true");
  await expect(page.getByRole("tab", { name: "Lineage" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Rename" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Drop" })).toHaveCount(0);
  expect(stubs.sent.filter((s) => s.path.includes("/lineage/"))).toEqual([]);
});
