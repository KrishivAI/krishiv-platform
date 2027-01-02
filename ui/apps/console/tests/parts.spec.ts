// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The parts every page is built from (src/lib/ui): the page head with its help, a field's help, and the filters above
// a list, each on a page that uses it. Dialogs and row menus are in branches.spec.ts.
import { expect, test, type Page } from "@playwright/test";
import { CAPABILITIES_CREATE_COMPUTE, NOW, stubApi, type Overrides, VOLUME_PAGE } from "./stubs";
import { fitsEverywhere } from "./widths";

const PHONE = { width: 360, height: 780 };
const B = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/branches";
const NONE: Overrides = { [`GET ${B}`]: { json: { items: [] } } };

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
}

test("the page's help opens from the keyboard, fits every screen, and Escape gives the focus back", async ({
  page,
}) => {
  await open(page, "/w/acme/catalog/__branches", NONE);
  await expect(page.getByRole("heading", { level: 1 })).toHaveCount(1);
  const button = page.getByRole("button", { name: "Help: Branches" });
  await button.focus();
  await page.keyboard.press("Enter");
  const panel = page.getByRole("dialog", { name: "Help: Branches" });
  await expect(panel).toBeVisible();
  await expect(button).toHaveAttribute("aria-expanded", "true");
  await fitsEverywhere(page, panel);
  await page.keyboard.press("Escape");
  await expect(panel).toBeHidden();
  await expect(button).toBeFocused();
});

test("the help stands at its button also when the page moves just as it opens", async ({ page }) => {
  await open(page, "/w/acme/catalog/__branches", NONE);
  const button = page.getByRole("button", { name: "Help: Branches" });
  // In one task: the panel shows, and the page is laid out anew before the browser sends the panel's toggle event.
  await button.evaluate((el: HTMLElement) => {
    el.click();
    el.style.marginLeft = "100px";
    window.dispatchEvent(new Event("resize"));
  });
  const panel = page.getByRole("dialog", { name: "Help: Branches" });
  await expect(panel).toBeVisible();
  const left = async (of: typeof panel) => Math.round((await of.boundingBox())?.x ?? -1);
  await expect.poll(async () => (await left(panel)) - (await left(button))).toBe(0);
});

test("a field's help opens inside its dialog, and Escape closes the help first", async ({ page }) => {
  await open(page, "/w/acme/catalog/__branches", NONE);
  await page.getByRole("button", { name: "New branch" }).click();
  const form = page.getByRole("dialog", { name: "New branch" });
  const button = form.getByRole("button", { name: "Help: Branch name" });
  await button.click();
  const panel = page.getByRole("dialog", { name: "Help: Branch name" });
  await expect(panel).toBeVisible();
  await fitsEverywhere(page, panel);
  await page.keyboard.press("Escape");
  await expect(panel).toBeHidden();
  await expect(form).toBeVisible();
  await expect(button).toBeFocused();
});

test("on a phone the fields are 16 px, so the browser does not zoom in", async ({ page }) => {
  await page.setViewportSize(PHONE);
  await open(page, "/w/acme/catalog/__branches", NONE);
  await page.getByRole("button", { name: "New branch" }).click();
  for (const label of ["Branch name", "Days to keep it"])
    await expect(page.getByRole("dialog").getByLabel(label, { exact: true })).toHaveCSS("font-size", "16px");
});

test("filters stand in the row, and behind one button on a phone that counts those that are set", async ({ page }) => {
  await open(page, "/w/acme/computes");
  const group = page.getByRole("group", { name: "Filter computes" });
  const status = group.getByLabel("State");
  await status.selectOption("running");
  await expect(group.getByRole("button")).toHaveCount(0);

  await page.setViewportSize(PHONE);
  await expect(status).toBeHidden();
  const button = group.getByRole("button", { name: "Filters (1)" });
  await expect(button).toHaveAttribute("aria-expanded", "false");
  await button.click();
  await expect(button).toHaveAttribute("aria-expanded", "true");
  await status.selectOption("");
  await expect(group.getByRole("button", { name: "Filters", exact: true })).toBeVisible();
  await fitsEverywhere(page, group);
});

const CAN_CREATE: Overrides = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_CREATE_COMPUTE },
};

test("an error in a form's closed section opens it and takes the focus, clear of the buttons", async ({ page }) => {
  await page.setViewportSize(PHONE);
  await open(page, "/w/acme/computes/new", CAN_CREATE);
  await page.getByLabel("Name", { exact: true }).fill("reports-s");
  const more = page.getByRole("heading", { name: "Engine, limits and where it runs" });
  const field = page.getByLabel("Queries at once", { exact: true });
  await expect(field).toBeHidden();
  await more.click();
  await field.fill("0");
  await more.click();
  await expect(field).toBeHidden();
  const save = page.getByRole("button", { name: "Create compute" });
  await save.click();
  await expect(field).toBeVisible();
  await expect(field).toBeFocused();
  await expect(field).toHaveAttribute("aria-invalid", "true");
  const [input, button] = [await field.boundingBox(), await save.boundingBox()];
  expect(input && button && input.y + input.height <= button.y).toBe(true);
});

test("a form's buttons stay in the window, and the page fits every screen", async ({ page }) => {
  await open(page, "/w/acme/computes/new", CAN_CREATE);
  await page.getByRole("heading", { name: "Engine, limits and where it runs" }).click();
  await page.setViewportSize(PHONE);
  await page.evaluate(() => window.scrollTo(0, 0));
  await expect(page.getByRole("button", { name: "Create compute" })).toBeInViewport({ ratio: 1 });
  await expect(page.getByRole("link", { name: "Cancel" })).toBeInViewport({ ratio: 1 });
  // The form scrolls under its buttons, but a field that takes the focus stops clear of them, also when they take two
  // lines (a longer language, larger text).
  const bar = page.locator(".k-formpage-actions");
  await bar.evaluate((el) => {
    el.style.flexDirection = "column";
  });
  expect((await bar.boundingBox())?.height).toBeGreaterThan(100);
  const covered = await page.locator(".k-formpage-cols").evaluate((cols) => {
    const buttons = document.querySelector(".k-formpage-actions");
    const fields = [...cols.querySelectorAll<HTMLElement>("input, select, textarea, summary")];
    const under = fields.filter((field) => {
      window.scrollTo({ top: 0, behavior: "instant" });
      field.focus();
      const top = buttons?.getBoundingClientRect().top ?? 0;
      return document.activeElement !== field || field.getBoundingClientRect().bottom > top;
    });
    return { fields: fields.length, under: under.map((f) => f.id || f.outerHTML.slice(0, 80)) };
  });
  expect(covered.fields).toBeGreaterThan(5);
  expect(covered.under).toEqual([]);
  await bar.evaluate((el) => el.removeAttribute("style"));
  await fitsEverywhere(page, page.locator("form.k-formpage"));
});

test("on a phone a page's first tab starts under its title, and its menu's icon ends with the content", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page, "/w/acme/catalog/main/raw/landing", VOLUME_PAGE);
  await expect(page.locator(".k-page-tabs .k-tab").first()).toBeVisible();
  await expect(page.locator(".k-page-head .k-btn--icon")).toBeVisible();
  const edges = await page.locator(".k-page").evaluate((el) => {
    // A page with a menu only: it stands beside the title, not in a row of buttons under it.
    for (const other of el.querySelectorAll(".k-page-head .actions > .k-btn")) other.remove();
    const head = el.querySelector(".k-page-head")?.getBoundingClientRect();
    const tab = el.querySelector<HTMLElement>(".k-page-tabs .k-tab");
    // A word shorter than the 44 px a tab has at least.
    tab?.replaceChildren("ab");
    const text = document.createRange();
    if (tab) text.selectNodeContents(tab);
    const button = el.querySelector(".k-page-head .actions > :last-child > .k-btn--icon");
    return {
      left: el.querySelector("h1")?.getBoundingClientRect().left ?? 0,
      right: head?.right ?? 0,
      text: text.getBoundingClientRect().left,
      tab: tab?.getBoundingClientRect().width,
      icon: button?.querySelector("svg")?.getBoundingClientRect().right,
      button: button?.getBoundingClientRect().width,
      sideways: document.documentElement.scrollWidth - document.documentElement.clientWidth,
    };
  });
  expect(Math.abs(edges.text - edges.left)).toBeLessThanOrEqual(1);
  expect(Math.abs((edges.icon ?? 0) - edges.right)).toBeLessThanOrEqual(1);
  expect(edges.tab).toBeGreaterThanOrEqual(44);
  expect(edges.button).toBeGreaterThanOrEqual(44);
  expect(edges.sideways).toBe(0);
});

test.describe("the steps back on a phone", () => {
  test.use({ viewport: { width: 390, height: 844 }, locale: "en-XA" });
  test("the row stands at its end, with this page's step in full, also when the font comes late", async ({ page }) => {
    await page.route("**/*.woff2", async (route) => {
      await new Promise((done) => setTimeout(done, 600));
      await route.fallback();
    });
    await open(page, "/w/acme/projects/sales/targets/prod/drift");
    await page.evaluate(() => document.fonts.ready);
    const row = page.locator(".k-crumbs");
    const hidden = () =>
      row.evaluate((el) => ({
        overflows: el.scrollWidth > el.clientWidth,
        past: Math.round(el.scrollWidth - el.clientWidth - el.scrollLeft),
      }));
    await expect.poll(hidden).toEqual({ overflows: true, past: 0 });
  });
});

test("a page's tabs stand closer on a phone, and closer still on the narrowest", async ({ page }) => {
  await open(page, "/w/acme/catalog/main/raw/landing", VOLUME_PAGE);
  const tabs = page.locator(".k-page-tabs");
  for (const [width, gap] of [
    [768, "24px"],
    [390, "16px"],
    [360, "12px"],
  ] as const) {
    await page.setViewportSize({ width, height: 844 });
    await expect(tabs).toHaveCSS("column-gap", gap);
  }
});

// No page of this console has such a section yet, so the test puts the frame's own markup (`Section.svelte`) on one.
test("on a phone a section that goes under the page is readable also while the layout has it closed", async ({
  page,
}) => {
  await open(page, "/w/acme/catalog/main/raw/landing", VOLUME_PAGE);
  await page.locator(".k-page").evaluate((el) => {
    el.insertAdjacentHTML(
      "afterend",
      `<aside class="k-section k-section--right shut k-section--phone" aria-label="Details">
        <div class="k-section-in"><div class="k-section-head"><h2>Details</h2></div><p>Runs at 09:00</p></div>
      </aside>`,
    );
  });
  const text = page.getByText("Runs at 09:00");
  await page.setViewportSize({ width: 1440, height: 900 });
  await expect(text).toBeHidden();
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(text).toBeVisible();
  const box = await text.boundingBox();
  expect(box?.height).toBeGreaterThan(0);
  expect(box?.x).toBeGreaterThanOrEqual(0);
  expect((box?.x ?? 0) + (box?.width ?? 0)).toBeLessThanOrEqual(390);
  // It takes its own place under the page and is not cut off.
  const section = page.getByRole("complementary", { name: "Details" });
  expect(await section.evaluate((el) => el.scrollHeight - el.clientHeight)).toBeLessThanOrEqual(1);
});
