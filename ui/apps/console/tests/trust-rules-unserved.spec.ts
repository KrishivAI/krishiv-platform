// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Trust rules while this release's server does not answer their routes (`TRUST_RULES_SERVED` false, ID2-1): the
// service principal's page has no such section and asks for none. When the handlers are mounted this file is skipped
// and `trust-rules.spec.ts` runs instead.
import { expect, test } from "@playwright/test";
import { TRUST_RULES_SERVED } from "../src/lib/trustrules/served";
import { NOW, SERVICE_PRINCIPALS, stubApi } from "./stubs";

test.skip(TRUST_RULES_SERVED, "the trust-rule routes are served");

test("the page offers no trust rules and asks for none", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page);
  await page.goto(`/org/service-principals/${SERVICE_PRINCIPALS.items[0]!.id}`);
  await stubs.settled();
  await expect(page.getByRole("heading", { name: "Tokens" })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Sign in without a secret" })).toHaveCount(0);
  expect(stubs.sent.filter((s) => s.path.includes("/trust-rules"))).toEqual([]);
});
