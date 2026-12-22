// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Compute policies while this release's server does not answer their routes (`COMPUTE_POLICIES_SERVED` false): the
// settings page has no link to them, and a direct visit is the console's not-found page with no request for the list.
// When the routes are served this file is skipped and `compute-policies.spec.ts` runs instead.
import { expect, test } from "@playwright/test";
import { COMPUTE_POLICIES_SERVED } from "../src/lib/compute-policies/served";
import { NOW, stubApi } from "./stubs";

test.skip(COMPUTE_POLICIES_SERVED, "the compute policy routes are served");

test("settings offer no way to compute policies, and their address is not found, with nothing asked", async ({
  page,
}) => {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page);
  await page.goto("/w/acme/settings");
  await stubs.settled();
  await expect(page.getByRole("heading", { name: "Settings", level: 1 })).toBeVisible();
  await expect(page.getByRole("main").getByRole("link", { name: "Compute policies" })).toHaveCount(0);

  await page.goto("/w/acme/settings/compute-policies");
  await expect(page.getByRole("heading", { name: "Not found", level: 1 })).toBeVisible();
  expect(stubs.sent.filter((s) => s.path.includes("/compute-policies"))).toEqual([]);
});
