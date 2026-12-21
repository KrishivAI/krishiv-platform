// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Secrets while this release's server does not answer their routes (`SECRETS_SERVED` false, PG2-g): the settings
// page has no link to them, and a direct visit is the console's not-found page with no request for the list. When the
// handlers are mounted this file is skipped and `secrets.spec.ts` runs instead.
import { expect, test } from "@playwright/test";
import { SECRETS_SERVED } from "../src/lib/secrets/served";
import { NOW, stubApi } from "./stubs";

test.skip(SECRETS_SERVED, "the secrets routes are served");

test("settings offer no way to secrets, and their address is not found, with nothing asked", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page);
  await page.goto("/w/acme/settings");
  await stubs.settled();
  await expect(page.getByRole("heading", { name: "Settings", level: 1 })).toBeVisible();
  await expect(page.getByRole("main").getByRole("link", { name: "Secrets" })).toHaveCount(0);

  await page.goto("/w/acme/settings/secrets");
  await expect(page.getByRole("heading", { name: "Not found", level: 1 })).toBeVisible();
  await expect(page.getByText("This page does not exist, or you cannot see it.")).toBeVisible();
  expect(stubs.sent.filter((s) => s.path.includes("/secrets"))).toEqual([]);
});
