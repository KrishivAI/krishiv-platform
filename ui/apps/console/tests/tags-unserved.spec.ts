// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Governed tags while this release's server does not answer their routes (`TAGS_SERVED` false): the settings page has
// no link to them, and a direct visit to the list or to one tag is the console's not-found page with no request. When the routes
// are served this file is skipped and `tags.spec.ts` runs instead.
import { expect, test } from "@playwright/test";
import { TAGS_SERVED } from "../src/lib/tags/served";
import { NOW, stubApi } from "./stubs";

test.skip(TAGS_SERVED, "the tags routes are served");

test("settings offer no way to tags, and their address is not found, with nothing asked", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page);
  await page.goto("/w/acme/settings");
  await stubs.settled();
  await expect(page.getByRole("heading", { name: "Settings", level: 1 })).toBeVisible();
  await expect(page.getByRole("main").getByRole("link", { name: "Tags" })).toHaveCount(0);

  for (const path of ["/w/acme/settings/tags", "/w/acme/settings/tags/tag_level"]) {
    await page.goto(path);
    await expect(page.getByRole("heading", { name: "Not found", level: 1 })).toBeVisible();
  }
  expect(stubs.sent.filter((s) => s.path.includes("/tags"))).toEqual([]);
});
