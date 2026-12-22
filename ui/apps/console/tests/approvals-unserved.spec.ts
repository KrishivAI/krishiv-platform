// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Approvals while this release's server cannot decide on a proposal (`APPROVALS_SERVED` false, AM-T7b): no menu entry,
// and both addresses are the console's not-found page with nothing asked. When the routes are served this file is
// skipped and `approvals.spec.ts` runs instead.
import { expect, test } from "@playwright/test";
import { APPROVALS_SERVED } from "../src/lib/approvals/served";
import { CAPABILITIES, NOW, stubApi } from "./stubs";
import { WAITING_UPDATE } from "./stubs-proposals";

test.skip(APPROVALS_SERVED, "the decisions on a proposal are served");

test("the menu has no Approvals, and its addresses are not found, with nothing asked", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
      json: { ...CAPABILITIES, pages: [...CAPABILITIES.pages, "approvals"] },
    },
  });
  await page.goto("/w/acme/access");
  await expect(page.getByRole("link", { name: "Access" })).toBeVisible();
  await expect(page.getByRole("link", { name: "Approvals" })).toHaveCount(0);
  for (const path of ["/w/acme/approvals", `/w/acme/approvals/${WAITING_UPDATE}`]) {
    await page.goto(path);
    await expect(page.getByRole("heading", { name: "Not found", level: 1 })).toBeVisible();
    await expect(page.getByText("This page does not exist, or you cannot see it.")).toBeVisible();
    await expect(page.getByRole("link", { name: "Approvals" })).toHaveCount(0);
  }
  expect(stubs.sent.filter((s) => s.path.includes("/proposals"))).toEqual([]);
});
