// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The frame's top bar and user menu: the drawer on a phone, and the theme.
import { expect, test } from "@playwright/test";
import { ME, stubApi } from "./stubs";

test.describe("drawer at 390", () => {
  test.use({ viewport: { width: 390, height: 900 } });

  test("the menu button opens the drawer; a link or Escape closes it", async ({ page }) => {
    const stubs = await stubApi(page);
    await page.goto("/w/acme");
    await stubs.settled();
    const nav = page.getByRole("navigation", { name: "Workspace" });
    await expect(nav).not.toBeInViewport();
    await page.getByRole("button", { name: "Open menu" }).click();
    await expect(page.getByRole("button", { name: "Close menu" })).toHaveAttribute("aria-expanded", "true");
    await expect(nav).toBeInViewport();
    await page.keyboard.press("Escape");
    await expect(nav).not.toBeInViewport();
    await page.getByRole("button", { name: "Open menu" }).click();
    await nav.getByRole("link", { name: "Home" }).click();
    await expect(page.getByRole("button", { name: "Open menu" })).toHaveAttribute("aria-expanded", "false");
  });

  test("with the keyboard: focus goes into the drawer and back, and never to a closed one", async ({ page }) => {
    const stubs = await stubApi(page);
    await page.goto("/w/acme");
    await stubs.settled();
    const nav = page.locator("#k-nav");
    await expect(nav).toBeHidden();
    const button = page.locator("button[aria-controls='k-nav']");
    await button.focus();
    await page.keyboard.press("Enter");
    await expect(nav.locator("a, button").first()).toBeFocused();
    await page.keyboard.press("Escape");
    await expect(button).toBeFocused();
    await expect(nav).toBeHidden();
    await page.keyboard.press("Enter");
    await nav.locator("a, button").last().focus();
    await page.keyboard.press("Tab");
    await expect(button).toHaveAttribute("aria-expanded", "false");
  });
});

test("the theme is saved with If-Match and applied", async ({ page }) => {
  const stubs = await stubApi(page);
  let patched: { ifMatch: string | undefined; body: unknown } | undefined;
  await page.route("**/api/v1/me", async (route) => {
    if (route.request().method() !== "PATCH") return route.fallback();
    patched = { ifMatch: route.request().headers()["if-match"], body: route.request().postDataJSON() };
    await route.fulfill({ json: { ...ME, theme: "dark", version: 2 } });
  });
  await page.goto("/w/acme");
  await stubs.settled();
  await page.getByRole("button", { name: /^Signed in as Asha Rao/ }).click();
  await page.getByRole("menuitemradio", { name: "Dark" }).click();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  expect(patched).toEqual({ ifMatch: '"1"', body: { theme: "dark" } });
});

test("the theme is a named group of the user menu, chosen with the keyboard", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.route("**/api/v1/me", (route) =>
    route.request().method() === "PATCH"
      ? route.fulfill({ json: { ...ME, theme: "dark", version: 2 } })
      : route.fallback(),
  );
  await page.goto("/w/acme");
  await stubs.settled();
  const userMenu = page.getByRole("button", { name: /^Signed in as Asha Rao/ });
  const themes = page.getByRole("menu").getByRole("group", { name: "Theme", exact: true });
  await userMenu.focus();
  await page.keyboard.press("Enter");
  await expect(themes.getByRole("menuitemradio")).toHaveText(["System", "Light", "Dark"]);
  await expect(themes.getByRole("menuitemradio", { name: "System", checked: true })).toBeVisible();
  const dark = themes.getByRole("menuitemradio", { name: "Dark" });
  for (let i = 0; i < 10 && !(await dark.evaluate((e) => e === document.activeElement)); i++)
    await page.keyboard.press("ArrowDown");
  await expect(dark).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await expect(userMenu).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(themes.getByRole("menuitemradio", { name: "Dark", checked: true })).toBeVisible();
});

test("the top bar names the workspace, with no menu of workspaces and no theme button", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.goto("/w/acme");
  await stubs.settled();
  const header = page.getByRole("banner");
  await expect(header.getByText("acme", { exact: true })).toHaveAttribute("title", "acme");
  await expect(header.getByRole("button", { name: /^acme/ })).toHaveCount(0);
  await expect(header.getByRole("button", { name: "Theme" })).toHaveCount(0);
});

test("help is in the pages and in the user menu's Docs link: the top bar has no button for it", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.goto("/w/acme");
  await stubs.settled();
  await expect(page.getByRole("banner").getByRole("button", { name: "Help" })).toHaveCount(0);
  await page.getByRole("button", { name: "Signed in as Asha Rao. Profile and sign out" }).click();
  await expect(page.getByRole("menuitem", { name: "Docs" })).toHaveAttribute("href", "https://krishiv.ai/docs");
});

test("a refused theme save keeps the server's theme", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.route("**/api/v1/me", async (route) => {
    if (route.request().method() !== "PATCH") return route.fallback();
    await route.fulfill({
      status: 412,
      json: { error: { code: "KRISHIV_CONFLICT", class: "conflict", message: "changed", support_id: "s-412" } },
    });
  });
  await page.goto("/w/acme");
  await stubs.settled();
  await page.getByRole("button", { name: /^Signed in as Asha Rao/ }).click();
  await page.getByRole("menuitemradio", { name: "Dark" }).click();
  await expect(page.locator("html")).not.toHaveAttribute("data-theme", /.+/);
});
