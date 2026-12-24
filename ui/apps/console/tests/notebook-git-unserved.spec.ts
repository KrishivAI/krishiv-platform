// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Git while this release's server does not answer the working-copy routes (`GIT_SERVED` false): a notebook inside a
// working copy has no Git menu item and nothing asks for the copies. When the handlers are mounted this file is skipped
// and `notebook-git.spec.ts` runs instead.
import { expect, test } from "@playwright/test";
import { GIT_SERVED } from "../src/lib/notebooks/served";
import { NB_FILE, relayNotebook, stubApi } from "./stubs";

test.skip(GIT_SERVED, "the git-copies routes are served");

test("a notebook in a working copy offers no Git, with nothing asked", async ({ page }) => {
  const stubs = await stubApi(page);
  const asked: string[] = [];
  page.on("request", (req) => {
    if (req.url().includes("/git-copies")) asked.push(req.url());
  });
  await page.route(
    (url) => url.pathname.endsWith("/notebook-tickets"),
    (route) =>
      route.fulfill({ json: { ticket: "nbt-1", right: "edit", generation: 3, expires_at: "2099-12-13T18:00:00Z" } }),
  );
  await page.route(
    (url) => url.pathname === `/k/notebooks/${NB_FILE}`,
    (route) => route.fulfill({ json: { ...relayNotebook("v1"), path: "git/shop/reports/late devices.ipynb" } }),
  );
  await page.goto(`/w/acme/notebooks/${NB_FILE}`);
  await stubs.settled();
  await page.getByRole("button", { name: "More notebook actions" }).click();
  await expect(page.getByRole("menuitem", { name: "Versions" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "Git" })).toHaveCount(0);
  expect(asked).toEqual([]);
});
