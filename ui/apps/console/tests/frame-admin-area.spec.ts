// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Who has the Admin area, and what it holds: one area where there is one workspace, and one for each workspace apart
// from the organization's where there are several.
import { expect, type Page, test } from "@playwright/test";
import { CAPABILITIES, ME, type Overrides, stubApi, WORKSPACE } from "./stubs";
import { fitsEverywhere } from "./widths";

const CAPS = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities";
const ONE: Overrides = { "GET /api/v1/org/workspaces": { json: { items: [WORKSPACE] } } };
const pages = (...ids: string[]): Overrides => ({ [CAPS]: { json: { ...CAPABILITIES, pages: ids } } });
const person = (organization_admin: boolean): Overrides => ({
  "GET /api/v1/me": { json: { ...ME, organization_admin } },
});
const WORK = ["home", "catalog", "sql", "files", "jobs", "pipelines", "computes", "queries"];
const ADMIN = pages(...WORK, "access", "usage", "audit", "settings");
const MEMBER = pages(...WORK, "approvals");

const OWN = ["Access", "Usage", "Audit", "Settings"];
const ALL = [
  ...["Overview", "Access", "People", "Teams", "Service principals", "Agents", "Sign-in"],
  ...["Usage", "Quotas", "Audit", "System health"],
  ...["Settings", "Feature flags"],
];

const area = (page: Page) => page.getByRole("navigation", { name: "Admin", exact: true });
const workspaceMenu = (page: Page) => page.getByRole("navigation", { name: "Workspace", exact: true });

test.describe("with one workspace", () => {
  test("an administrator has one area with the pages of both, on either address", async ({ page }) => {
    const stubs = await stubApi(page, { ...ONE, ...ADMIN });
    await page.goto("/w/acme");
    await stubs.settled();
    await workspaceMenu(page).getByRole("link", { name: "Admin", exact: true }).click();
    await expect(page).toHaveURL(/\/w\/acme\/access$/);
    await expect(area(page).getByRole("link")).toHaveText(ALL);
    await expect(page.getByRole("banner").getByText("Admin", { exact: true })).toBeVisible();
    await area(page).getByRole("link", { name: "People", exact: true }).click();
    await expect(page).toHaveURL(/\/org\/people$/);
    await expect(area(page).getByRole("link")).toHaveText(ALL);
    await expect(area(page).getByRole("link", { name: "People", exact: true })).toHaveAttribute("aria-current", "page");
    await expect(page.getByRole("link", { name: "Back to the workspace" })).toHaveAttribute("href", "/w/acme");
  });

  test("a workspace admin who does not administer the organization has the workspace's pages", async ({ page }) => {
    const stubs = await stubApi(page, { ...ONE, ...ADMIN, ...person(false) });
    await page.goto("/w/acme/settings");
    await expect(area(page).getByRole("link")).toHaveText(OWN);
    expect(stubs.sent.map((s) => s.path)).not.toContain("/api/v1/org");
  });

  test("the search and its keys work on each of the area's pages", async ({ page }) => {
    const stubs = await stubApi(page, { ...ONE, ...ADMIN });
    for (const path of ["/w/acme/access", "/org/people"]) {
      await page.goto(path);
      await stubs.idle();
      await expect(area(page).getByRole("link")).toHaveText(ALL);
      await page.keyboard.press("?");
      await expect(page.getByRole("dialog", { name: "Keyboard shortcuts" })).toBeVisible();
      await page.keyboard.press("Escape");
      await expect(page.getByRole("dialog")).toHaveCount(0);
      await page.keyboard.press("Control+k");
      await expect(page.getByRole("dialog").getByRole("combobox")).toBeFocused();
      await page.keyboard.press("Escape");
      await expect(page.getByRole("dialog")).toHaveCount(0);
    }
  });

  // Below 768 px the area is a drawer, which the frame's own tests open.
  test("the area fits every screen it is docked on", async ({ page }) => {
    await stubApi(page, { ...ONE, ...ADMIN });
    await page.goto("/w/acme/access");
    await expect(area(page).getByRole("link")).toHaveText(ALL);
    await fitsEverywhere(page, area(page), { from: 768 });
  });
});

test.describe("with several workspaces", () => {
  test("a workspace's area holds its own pages, and says which workspace it is", async ({ page }) => {
    await stubApi(page, ADMIN);
    await page.goto("/w/acme/access");
    await expect(area(page).getByRole("link")).toHaveText(OWN);
    await expect(page.getByRole("banner").getByText("Admin · acme", { exact: true })).toBeVisible();
    await expect(page.getByRole("link", { name: "Back to acme" })).toHaveAttribute("href", "/w/acme");
  });

  test("the organization's area is apart, and holds no page of a workspace", async ({ page }) => {
    await stubApi(page, ADMIN);
    await page.goto("/org/people");
    await expect(area(page).getByRole("link", { name: "Workspaces", exact: true })).toBeVisible();
    for (const name of ["Access", "Usage"])
      await expect(area(page).getByRole("link", { name, exact: true })).toHaveCount(0);
  });
});

for (const [edition, workspaces] of [
  ["one workspace", ONE],
  ["several workspaces", {}],
] as const)
  test(`a member has no Admin entry and none of its pages, with ${edition}`, async ({ page }) => {
    const stubs = await stubApi(page, { ...workspaces, ...MEMBER, ...person(false) });
    await page.goto("/w/acme");
    await stubs.settled();
    const menu = workspaceMenu(page);
    await expect(menu.getByRole("link", { name: "Catalog", exact: true })).toBeVisible();
    for (const name of ["Admin", ...OWN]) await expect(menu.getByRole("link", { name, exact: true })).toHaveCount(0);
    // What waits for an answer stays in reach.
    await expect(menu.getByRole("link", { name: /^Requests/ })).toBeVisible();
  });
