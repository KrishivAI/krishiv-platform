// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Compare runs while this release does not show it (`COMPARE_SHOWN` false): a run's page has no link to it, and its
// address is the console's not-found page with no run asked for. When it ships this file is skipped and
// `jobs-compare.spec.ts` runs instead.
import { expect, test } from "@playwright/test";
import { COMPARE_SHOWN } from "../src/lib/jobs/compare-shown";
import { NOW, stubApi } from "./stubs";

test.skip(COMPARE_SHOWN, "this release shows Compare runs");

test("a run offers no comparison, and its address is not found, with nothing asked", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page);
  await page.goto("/w/acme/jobs/daily_device_stats/runs/run_212");
  await stubs.settled();
  await expect(page.getByRole("heading", { name: "Run run_212", level: 1 })).toBeVisible();
  await expect(page.getByRole("main").getByRole("link", { name: "Compare" })).toHaveCount(0);

  const before = stubs.sent.length;
  await page.goto("/w/acme/jobs/daily_device_stats/compare?a=run_211&b=run_212");
  await expect(page.getByRole("heading", { name: "Not found", level: 1 })).toBeVisible();
  await expect(page.getByText("This page does not exist, or you cannot see it.")).toBeVisible();
  expect(stubs.sent.slice(before).filter((s) => /\/(runs|jobs)\b/.test(s.path))).toEqual([]);
});
