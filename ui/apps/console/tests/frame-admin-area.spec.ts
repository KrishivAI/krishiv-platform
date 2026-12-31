// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Who has the settings, and what it holds: one area where there is one workspace, and one for each workspace apart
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

const OWN = ["Access", "Computes", "Usage", "Audit", "General"];
const ALL = [
  ...["Overview", "Access", "People", "Teams", "Service principals", "Agents", "Sign-in"],
  ...["Computes", "Usage", "Quotas", "Audit", "System health"],
  ...["General", "Feature flags"],
];

const area = (page: Page) => page.getByRole("navigation", { name: "Settings", exact: true });
const workspaceMenu = (page: Page) => page.getByRole("navigation", { name: "Workspace", exact: true });

test.describe("with one workspace", () => {
  test("an administrator has one area with the pages of both, on either address", async ({ page }) => {
    const stubs = await stubApi(page, { ...ONE, ...ADMIN });
    await page.goto("/w/acme");
    await stubs.settled();
    await workspaceMenu(page).getByRole("link", { name: "Settings", exact: true }).click();
    await expect(page).toHaveURL(/\/w\/acme\/access$/);
    await expect(area(page).getByRole("link")).toHaveText(ALL);
    await area(page).getByRole("link", { name: "People", exact: true }).click();
    await expect(page).toHaveURL(/\/org\/people$/);
    await expect(area(page).getByRole("link")).toHaveText(ALL);
    await expect(area(page).getByRole("link", { name: "People", exact: true })).toHaveAttribute("aria-current", "page");
    await expect(workspaceMenu(page).getByRole("link", { name: "Settings" })).toHaveAttribute("aria-current", "page");
    await expect(workspaceMenu(page).getByRole("link", { name: "Home" })).toHaveAttribute("href", "/w/acme");
  });

  test("a workspace admin who does not administer the organization has the workspace's pages", async ({ page }) => {
    const stubs = await stubApi(page, { ...ONE, ...ADMIN, ...person(false) });
    await page.goto("/w/acme/settings");
    await expect(area(page).getByRole("link")).toHaveText(OWN);
    await stubs.idle();
    // The organization's name and the workspaces, which every member may read: nothing else of the organization.
    const read = stubs.sent.map((s) => s.path).filter((p) => p.startsWith("/api/v1/org"));
    expect(read.filter((p) => p !== "/api/v1/org" && !p.startsWith("/api/v1/org/workspaces"))).toEqual([]);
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

  // Below 1024 px the section starts closed.
  test("the area fits every screen it starts open on", async ({ page }) => {
    await stubApi(page, { ...ONE, ...ADMIN });
    await page.goto("/w/acme/access");
    await expect(area(page).getByRole("link")).toHaveText(ALL);
    await fitsEverywhere(page, area(page), { from: 1024 });
  });
});

test.describe("with several workspaces", () => {
  test("a workspace's area holds its own pages, and says which workspace it is", async ({ page }) => {
    await stubApi(page, ADMIN);
    await page.goto("/w/acme/access");
    await expect(area(page).getByRole("link")).toHaveText(OWN);
    await expect(page.getByRole("banner").getByRole("button", { name: "acme. Change workspace" })).toBeVisible();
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
  test(`a member's settings hold the computes only, with ${edition}`, async ({ page }) => {
    const stubs = await stubApi(page, { ...workspaces, ...MEMBER, ...person(false) });
    await page.goto("/w/acme");
    await stubs.settled();
    const menu = workspaceMenu(page);
    // What waits for an answer stays in reach.
    await expect(menu.getByRole("link")).toHaveText(["Home", "Data", "SQL", "Jobs", "Activity", "Settings"]);
    await menu.getByRole("link", { name: "Settings" }).click();
    await expect(page).toHaveURL(/\/w\/acme\/computes$/);
    await expect(area(page).getByRole("link")).toHaveText(["Computes"]);
  });
