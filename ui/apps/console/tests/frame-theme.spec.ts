// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The frame's top bar and user menu: the bar at the bottom of a phone, and the theme.
import { expect, test } from "@playwright/test";
import { ME, stubApi, WORKSPACES } from "./stubs";

test.describe("the menu at 390", () => {
  test.use({ viewport: { width: 390, height: 900 } });

  test("it is a bar at the bottom of the window; More lists the other pages", async ({ page }) => {
    const stubs = await stubApi(page);
    await page.goto("/w/acme");
    await stubs.settled();
    const nav = page.getByRole("navigation", { name: "Workspace" });
    await expect(nav.getByRole("link")).toHaveText(["Home", "Data", "SQL", "Jobs"]);
    const bar = await nav.boundingBox();
    expect(Math.round((bar?.y ?? 0) + (bar?.height ?? 0))).toBe(900);
    const more = nav.getByRole("button", { name: "More" });
    await expect(more).toHaveAttribute("aria-expanded", "false");
    await more.click();
    await expect(more).toHaveAttribute("aria-expanded", "true");
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("More");
    // The page is not there while its place is taken.
    await expect(page.getByRole("main")).toBeHidden();
    await page.getByRole("link", { name: "Activity" }).click();
    await expect(page).toHaveURL(/\/w\/acme\/queries$/);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Activity");
    await expect(more).toHaveAttribute("aria-expanded", "false");
  });

  test("with the keyboard: More takes the focus, Escape gives it back to the button", async ({ page }) => {
    const stubs = await stubApi(page);
    await page.goto("/w/acme");
    await stubs.settled();
    const more = page.getByRole("button", { name: "More", exact: true });
    await more.focus();
    await page.keyboard.press("Enter");
    await expect(page.getByRole("heading", { level: 1, name: "More" })).toBeFocused();
    await page.keyboard.press("Escape");
    await expect(more).toBeFocused();
    await expect(more).toHaveAttribute("aria-expanded", "false");
    await expect(page.getByRole("main")).toBeVisible();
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

test("the top bar names the workspace, and its menu opens another one", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.goto("/w/acme");
  await stubs.settled();
  const header = page.getByRole("banner");
  await expect(header.getByRole("button", { name: "Theme" })).toHaveCount(0);
  await header.getByRole("button", { name: "acme. Change workspace" }).click();
  await expect(page.getByRole("menuitemradio", { name: "acme", checked: true })).toBeFocused();
  await page.getByRole("menuitemradio", { name: "beta" }).click();
  await expect(page).toHaveURL(/\/w\/beta$/);
  await expect(header.getByRole("button", { name: "beta. Change workspace" })).toBeVisible();
});

for (const [width, height] of [
  [1440, 600],
  [390, 844],
] as const) {
  test(`with many workspaces the last one is reached in the menu at ${width}`, async ({ page }) => {
    await page.setViewportSize({ width, height });
    const [first] = WORKSPACES.items;
    const more = Array.from({ length: 60 }, (_, i) => ({ ...first, id: `ws_${i}`, name: `team_${i}` }));
    const stubs = await stubApi(page, {
      "GET /api/v1/org/workspaces": { json: { items: [...WORKSPACES.items, ...more] } },
    });
    await page.goto("/w/acme");
    await stubs.settled();
    await page.getByRole("banner").getByRole("button", { name: "acme. Change workspace" }).click();
    const last = page.getByRole("menuitemradio", { name: "team_59" });
    await last.scrollIntoViewIfNeeded();
    // Whole in the window, and above the bar at the bottom of a phone.
    const box = await last.boundingBox();
    const bar = width === 390 ? await page.getByRole("navigation", { name: "Workspace" }).boundingBox() : null;
    expect((box?.y ?? 0) + (box?.height ?? 0)).toBeLessThanOrEqual(bar?.y ?? height);
    await last.click();
    await expect(page).toHaveURL(/\/w\/team_59$/);
  });
}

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
