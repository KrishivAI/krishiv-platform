// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The frame of the organization's settings and of the pages outside a workspace.
import { expect, test } from "@playwright/test";
import { ME, type Overrides, stubApi } from "./stubs";
import { fitsEverywhere } from "./widths";

test.describe("the organization's settings", () => {
  const NOT_ADMIN: Overrides = { "GET /api/v1/me": { json: { ...ME, organization_admin: false } } };

  test("/org is the Overview for an organization administrator, under the settings' menu", async ({ page }) => {
    await stubApi(page);
    await page.goto("/org");
    await expect(page).toHaveURL(/\/org$/);
    await expect(page).toHaveTitle("Overview · Settings · Krishiv Console");
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Overview");
    const nav = page.getByRole("navigation", { name: "Settings" });
    await expect(nav.getByRole("link")).toHaveText([
      "Overview",
      "People",
      "Teams",
      "Service principals",
      "Agents",
      "Sign-in",
      "Quotas",
      "Audit",
      "System health",
      "General",
      "Workspaces",
      "Feature flags",
    ]);
    await expect(nav.getByRole("link", { name: "Overview" })).toHaveAttribute("aria-current", "page");
    const header = page.getByRole("banner");
    await expect(header.getByText("Acme Data", { exact: true })).toBeVisible();
    // No search and no workspace: the button of the menu's section and the user menu only.
    await expect(header.getByRole("button")).toHaveCount(2);
    await expect(header.getByRole("button", { name: "Signed in as Asha Rao. Profile and sign out" })).toBeVisible();
  });

  test("Ctrl K and / open no palette there", async ({ page }) => {
    const stubs = await stubApi(page);
    await page.goto("/org/people");
    await stubs.settled();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("People");
    await page.keyboard.press("Control+k");
    await page.keyboard.press("/");
    await expect(page.locator("dialog.k-palette")).toHaveCount(0);
  });

  test("the menu is that of the workspace used last, with Settings marked", async ({ page }) => {
    await stubApi(page);
    await page.addInitScript(() => localStorage.setItem("krishiv.lastWorkspace", "beta"));
    await page.goto("/org/people");
    const menu = page.getByRole("navigation", { name: "Workspace" });
    await expect(menu.getByRole("link", { name: "Settings" })).toHaveAttribute("aria-current", "page");
    await menu.getByRole("link", { name: "Home" }).click();
    await expect(page).toHaveURL(/\/w\/beta$/);
  });

  test("it is that of the first workspace when the last one is gone, and empty without any", async ({ page }) => {
    const overrides: Overrides = {};
    await stubApi(page, overrides);
    await page.addInitScript(() => localStorage.setItem("krishiv.lastWorkspace", "deleted"));
    await page.goto("/org/people");
    const menu = page.getByRole("navigation", { name: "Workspace" });
    await expect(menu.getByRole("link", { name: "Home" })).toHaveAttribute("href", "/w/acme");
    overrides["GET /api/v1/org/workspaces"] = { json: { items: [] } };
    await page.reload();
    await expect(page.getByRole("banner").getByText("Acme Data", { exact: true })).toBeVisible();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("People");
    await expect(menu.getByRole("link")).toHaveCount(0);
  });

  test("without the organization's name the top bar has none", async ({ page }) => {
    const stubs = await stubApi(page, { "GET /api/v1/org": { status: 404, json: {} } });
    await page.goto("/org/people");
    await stubs.settled();
    await expect(page.locator(".k-org")).toHaveCount(0);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("People");
  });

  for (const path of [
    "/org",
    "/org/people",
    "/org/sign-in",
    "/org/workspaces",
    "/org/settings",
    "/org/quotas",
    "/org/flags",
    "/org/audit",
    "/org/system",
    "/org/system/backups",
  ]) {
    test(`${path} is not found for anyone else, and nothing of the organization is read`, async ({ page }) => {
      const stubs = await stubApi(page, NOT_ADMIN);
      await page.goto(path);
      await expect(page.getByRole("heading", { level: 1 })).toHaveText("Not found");
      await expect(page).toHaveTitle("Not found · Krishiv Console");
      await expect(page).toHaveURL(path);
      await expect(page.getByRole("navigation")).toHaveCount(0);
      expect(stubs.sent.map((s) => s.path).filter((p) => p.startsWith("/api/v1/org"))).toEqual([]);
    });
  }

  test("the user menu leads to the settings of the organization, for organization administrators only", async ({
    page,
  }) => {
    const overrides: Overrides = {};
    const stubs = await stubApi(page, overrides);
    const entry = page.getByRole("menuitem", { name: "Settings", exact: true });
    const userMenu = page.getByRole("button", { name: "Signed in as Asha Rao. Profile and sign out" });
    await page.goto("/w/acme");
    await stubs.settled();
    await userMenu.click();
    await expect(entry).toHaveAttribute("href", "/org");
    Object.assign(overrides, NOT_ADMIN);
    await page.reload();
    await userMenu.click();
    await expect(page.getByRole("menuitem", { name: "My profile" })).toBeVisible();
    await expect(entry).toHaveCount(0);
  });
});

test.describe("outside a workspace", () => {
  test("/me has the menu of the workspace used last, and the palette", async ({ page }) => {
    await stubApi(page);
    await page.addInitScript(() => localStorage.setItem("krishiv.lastWorkspace", "beta"));
    await page.goto("/me");
    const header = page.getByRole("banner");
    const menu = page.getByRole("navigation", { name: "Workspace" });
    await expect(menu.getByRole("link", { name: "Home" })).toHaveAttribute("href", "/w/beta");
    await expect(header.getByRole("button", { name: "Find or do anything" })).toBeVisible();
  });

  test("/me has the person's own pages in the menu", async ({ page }) => {
    await stubApi(page);
    await page.goto("/me");
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("My profile");
    const nav = page.getByRole("navigation", { name: "Your account" });
    await expect(nav.getByRole("link")).toHaveText(["My profile", "My tokens"]);
    await expect(nav.getByRole("link", { name: "My profile" })).toHaveAttribute("aria-current", "page");
  });

  test("the palette has commands only: nothing is searched", async ({ page }) => {
    const stubs = await stubApi(page);
    await page.goto("/me");
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("My profile");
    await page.getByRole("button", { name: "Find or do anything" }).click();
    const palette = page.getByRole("dialog", { name: "Search and commands" });
    await fitsEverywhere(page, palette, { modal: true });
    await palette.getByRole("combobox").fill("tokens");
    await expect(palette.getByRole("option")).toHaveText(["Go to My tokens"]);
    expect(stubs.sent.some((s) => s.path.endsWith("/search"))).toBe(false);
  });
});
