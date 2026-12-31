// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of the Admin area with one workspace: what an administrator has, and what a member has. On a phone the
// menu is a drawer, so it is opened first.
import { expect, test } from "@playwright/test";
import { CAPABILITIES, ME, NOW, type Overrides, stubApi, WORKSPACE } from "./stubs";

const CAPS = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities";
const ONE: Overrides = { "GET /api/v1/org/workspaces": { json: { items: [WORKSPACE] } } };
const WORK = ["home", "catalog", "sql", "files", "jobs", "pipelines", "computes", "queries"];
const who = (organization_admin: boolean, ...more: string[]): Overrides => ({
  ...ONE,
  "GET /api/v1/me": { json: { ...ME, organization_admin } },
  [CAPS]: { json: { ...CAPABILITIES, pages: [...WORK, ...more] } },
});
const ADMIN = who(true, "access", "usage", "audit", "settings");
const MEMBER = who(false, "approvals");

test.skip(!process.env.KRISHIV_SCREENSHOTS, "screenshots run in the pinned container: scripts/e2e-container.sh");

for (const { name, path, menu, last, overrides } of [
  { name: "admin-area-home", path: "/w/acme", menu: "Workspace", last: "Settings", overrides: ADMIN },
  { name: "admin-area-access", path: "/w/acme/access", menu: "Settings", last: "Feature flags", overrides: ADMIN },
  { name: "admin-area-people", path: "/org/people", menu: "Settings", last: "Feature flags", overrides: ADMIN },
  { name: "admin-area-member", path: "/w/acme", menu: "Workspace", last: /^Activity/, overrides: MEMBER },
])
  for (const theme of ["light", "dark"] as const)
    for (const width of [360, 1440])
      test.describe(`${name} ${theme} ${width}`, () => {
        test.use({ viewport: { width, height: 900 }, colorScheme: theme });
        test("matches its picture", async ({ page }) => {
          await page.clock.setFixedTime(new Date(NOW));
          const stubs = await stubApi(page, overrides);
          await page.goto(path);
          await stubs.idle();
          if (width < 768) {
            await page.getByRole("button", { name: "More", exact: true }).click();
            await expect(page.getByRole("heading", { level: 1, name: "More" })).toBeVisible();
          } else {
            const area = page.getByRole("navigation", { name: menu, exact: true });
            // The name goes on with the number of requests that wait, once it is read.
            await expect(area.getByRole("link", { name: new RegExp(`^${last}`) })).toBeVisible();
          }
          await stubs.idle();
          await expect(page).toHaveScreenshot(`${name}-${theme}-${width}.png`, { maxDiffPixelRatio: 0.002 });
        });
      });
