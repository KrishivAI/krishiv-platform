// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The section beside a page: its border dragged, moved with the arrow keys and double-clicked, the button that closes
// and opens it, and the layout that is there again after a reload. The settings are the page that has one.
import { expect, test, type Page } from "@playwright/test";
import { stubApi } from "./stubs";

const section = (page: Page) => page.getByRole("complementary", { name: "Settings" });
const border = (page: Page) => page.getByRole("separator", { name: "Width of the left section" });
const width = async (page: Page) => Math.round((await section(page).boundingBox())?.width ?? 0);
async function open(page: Page) {
  const stubs = await stubApi(page);
  await page.goto("/w/acme/access");
  await stubs.settled();
  await expect(section(page).getByRole("link", { name: "Access" })).toBeVisible();
}
async function drag(page: Page, by: number) {
  const box = await border(page).boundingBox();
  if (!box) throw new Error("the border has no place");
  const [x, y] = [box.x + box.width / 2, box.y + 200];
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x + by / 2, y);
  await page.mouse.move(x + by, y);
  await page.mouse.up();
}

test("the border is dragged, and the width is there again after a reload", async ({ page }) => {
  await open(page);
  expect(await width(page)).toBe(260);
  await drag(page, 100);
  await expect.poll(() => width(page)).toBe(360);
  await expect(border(page)).toHaveAttribute("aria-valuenow", "360");
  await page.reload();
  await expect.poll(() => width(page)).toBe(360);
  await border(page).dblclick();
  await expect.poll(() => width(page)).toBe(260);
});

test("dragged nearly shut it closes, stays closed, and its button opens it again", async ({ page }) => {
  await open(page);
  await drag(page, -220);
  await expect(section(page)).toBeHidden();
  await page.reload();
  const button = page.getByRole("banner").getByRole("button", { name: "Left section" });
  await expect(button).toHaveAttribute("aria-pressed", "false");
  await expect(section(page)).toBeHidden();
  await button.click();
  await expect(button).toHaveAttribute("aria-pressed", "true");
  await expect.poll(() => width(page)).toBe(260);
});

test("the arrow keys move the border, close the section and open it", async ({ page }) => {
  await open(page);
  await border(page).focus();
  await page.keyboard.press("ArrowRight");
  await expect(border(page)).toHaveAttribute("aria-valuenow", "284");
  for (let i = 0; i < 6; i++) await page.keyboard.press("ArrowLeft");
  await expect(border(page)).toHaveAttribute("aria-valuenow", "0");
  await expect(border(page)).toBeFocused();
  await page.keyboard.press("ArrowRight");
  await expect(border(page)).toHaveAttribute("aria-valuenow", "160");
});

test("a window resized on a page without a section has its new width when a section comes back", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page);
  const most = await border(page).getAttribute("aria-valuemax");
  await page.getByRole("navigation", { name: "Workspace" }).getByRole("link", { name: "Home" }).click();
  await expect(page.getByRole("separator")).toHaveCount(0);
  await page.setViewportSize({ width: 1000, height: 900 });
  await page.goBack();
  await expect(border(page)).not.toHaveAttribute("aria-valuemax", most ?? "");
  const now = await border(page).getAttribute("aria-valuemax");
  await page.reload();
  await expect(border(page)).toHaveAttribute("aria-valuemax", now ?? "");
});

test("a page without a section has no border and no button for one", async ({ page }) => {
  await open(page);
  await page.getByRole("navigation", { name: "Workspace" }).getByRole("link", { name: "Home" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(/^Good /);
  await expect(page.getByRole("separator")).toHaveCount(0);
  await expect(page.getByRole("banner").getByRole("button", { name: "Left section" })).toHaveCount(0);
});

test("the widest screens keep the page's margins equal", async ({ page }) => {
  await page.setViewportSize({ width: 3440, height: 1440 });
  const stubs = await stubApi(page);
  await page.goto("/w/acme");
  await stubs.settled();
  const main = await page.getByRole("main").boundingBox();
  const box = await page.locator("main .k-page").first().boundingBox();
  if (!main || !box) throw new Error("no page to measure");
  expect(Math.abs(box.x - main.x - (main.x + main.width - box.x - box.width))).toBeLessThanOrEqual(1);
});

test("a page that fills the window has no padding beside an open section either", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.goto("/w/acme/sql");
  await stubs.settled();
  const full = page.locator("main .k-page--full");
  await expect(full).toHaveCSS("padding", "0px");
  // As the frame marks itself while a section is open.
  await page.locator(".k-app").evaluate((app) => app.setAttribute("data-left", ""));
  await expect(full).toHaveCSS("padding", "0px");
});
