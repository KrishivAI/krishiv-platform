// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The changes outside a project while this release's server does not answer their route (`DRIFT_SERVED` false, VC3-S):
// the target has no link to them, and a direct visit is the console's not-found page with no request for them. When
// the handler is mounted this file is skipped and `drift.spec.ts` runs instead.
import { expect, test } from "@playwright/test";
import { DRIFT_SERVED } from "../src/lib/projects/served";
import { NOW, stubApi } from "./stubs";

test.skip(DRIFT_SERVED, "the drift route is served");

test("a target offers no way to the changes, and their address is not found, with nothing asked", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page);
  await page.goto("/w/acme/projects/sales/targets/prod");
  await stubs.settled();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("sales, target prod");
  await expect(page.getByRole("link", { name: "Changes outside the project" })).toHaveCount(0);

  await page.goto("/w/acme/projects/sales/targets/prod/drift");
  await expect(page.getByRole("heading", { name: "Not found", level: 1 })).toBeVisible();
  await expect(page.getByText("This page does not exist, or you cannot see it.")).toBeVisible();
  expect(stubs.sent.filter((s) => s.path.includes("/drift"))).toEqual([]);
});
