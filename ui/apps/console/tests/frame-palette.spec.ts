// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The command palette.
import { expect, test, type Page } from "@playwright/test";
import { NOT_LOADED, refuseNewChunks } from "./chunks";
import { type Overrides, searched, stubApi, WORKSPACE } from "./stubs";

test.describe("palette", () => {
  for (const key of ["Control+k", "/"]) {
    test(`${key} opens it with the commands`, async ({ page }) => {
      const stubs = await stubApi(page);
      await page.goto("/w/acme");
      await stubs.settled();
      await page.keyboard.press(key);
      const palette = page.getByRole("dialog", { name: "Search and commands" });
      await expect(palette).toBeVisible();
      await expect(palette.getByRole("combobox")).toBeFocused();
      await expect(palette.getByRole("option", { name: "Go to SQL" })).toBeVisible();
      await page.keyboard.press("Escape");
      await expect(palette).toBeHidden();
    });
  }

  test("opened again before Escape's close event arrives, it stays open", async ({ page }) => {
    const stubs = await stubApi(page);
    await page.goto("/w/acme");
    await stubs.settled();
    await page.keyboard.press("Control+k");
    const palette = page.getByRole("dialog", { name: "Search and commands" });
    await expect(palette).toBeVisible();
    // What Escape does (`cancel`, then close; the `close` event comes in a later task), and Ctrl K in the same task.
    await page.evaluate(async () => {
      const dialog = document.querySelector("dialog.k-palette") as HTMLDialogElement;
      dialog.dispatchEvent(new Event("cancel"));
      dialog.close();
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "k", ctrlKey: true, bubbles: true }));
      // Let the queued `close` event run before looking.
      await new Promise((done) => setTimeout(done, 50));
    });
    await expect(palette).toBeVisible();
  });

  test("its code does not load: the page says so, stays, and offers a reload", async ({ page }) => {
    const chunks = await refuseNewChunks(page);
    const stubs = await stubApi(page);
    await page.goto("/w/acme");
    await stubs.settled();
    chunks.failing = true;
    // On a page scrolled down, the message still comes into view, clear of the top bar.
    await page.getByRole("main").evaluate((main) => (main.style.minHeight = "3000px"));
    await page.evaluate(() => scrollTo(0, 2000));
    expect(await page.evaluate(() => scrollY)).toBeGreaterThan(1000);
    await page.keyboard.press("Control+k");
    const main = page.getByRole("main");
    await expect(main.getByRole("heading", NOT_LOADED)).toBeInViewport({ ratio: 1 });
    const top = await page.getByRole("banner").boundingBox();
    const said = await main.getByRole("heading", NOT_LOADED).boundingBox();
    expect(said?.y ?? 0).toBeGreaterThanOrEqual((top?.y ?? 0) + (top?.height ?? Infinity));
    await expect(page.getByRole("heading", { level: 1 })).toHaveText(/^Good (morning|afternoon|evening), Asha$/);
    expect(chunks.refused).toBeGreaterThan(0);
    chunks.failing = false;
    await main.getByRole("button", { name: "Reload" }).click();
    await expect(main.getByRole("heading", NOT_LOADED)).toHaveCount(0);
    // The page is back: before that, nothing listens for the key.
    await expect(page.getByRole("heading", { level: 1 })).toHaveText(/^Good (morning|afternoon|evening), Asha$/);
    await page.keyboard.press("Control+k");
    const palette = page.getByRole("dialog", { name: "Search and commands" });
    await expect(palette.getByRole("combobox")).toBeFocused();
  });

  test("its code does not load: the message goes with the next page", async ({ page }) => {
    const chunks = await refuseNewChunks(page);
    const stubs = await stubApi(page);
    await page.goto("/w/acme/activity");
    await stubs.settled();
    // The list is a part of its own: all of the next page's code is here.
    await expect(page.getByRole("main").getByRole("listitem").first()).toBeVisible();
    await page.goto("/w/acme");
    await expect(page.getByRole("heading", { level: 1 })).toHaveText(/^Good (morning|afternoon|evening), Asha$/);
    chunks.failing = true;
    await page.keyboard.press("Control+k");
    await expect(page.getByRole("heading", NOT_LOADED)).toBeVisible();
    await page.getByRole("navigation").getByRole("link", { name: "Activity" }).click();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Activity");
    await expect(page.getByRole("heading", NOT_LOADED)).toHaveCount(0);
  });

  test("typed, it filters the commands", async ({ page }) => {
    const stubs = await stubApi(page);
    await page.goto("/w/acme");
    await stubs.settled();
    await page.keyboard.press("Control+k");
    const palette = page.getByRole("dialog", { name: "Search and commands" });
    await palette.getByRole("combobox").fill("theme");
    await expect(palette.getByRole("option")).toHaveText(["Theme: System", "Theme: Light", "Theme: Dark"]);
    await palette.getByRole("combobox").fill("zzz");
    await expect(palette.getByText("Nothing you can see matches “zzz”.")).toBeVisible();
  });

  test("/ typed into a field does not open it", async ({ page }) => {
    const stubs = await stubApi(page);
    await page.goto("/w/acme");
    await stubs.settled();
    await page.keyboard.press("Control+k");
    const palette = page.getByRole("dialog", { name: "Search and commands" });
    await palette.getByRole("combobox").fill("a/b");
    await expect(palette.getByRole("combobox")).toHaveValue("a/b");
  });

  test("Enter opens the chosen command", async ({ page }) => {
    const stubs = await stubApi(page);
    await page.goto("/w/acme");
    await stubs.settled();
    await page.keyboard.press("Control+k");
    const palette = page.getByRole("dialog", { name: "Search and commands" });
    await palette.getByRole("combobox").fill("go to sql");
    await expect(palette.getByRole("option")).toHaveText(["Go to SQL"]);
    await page.keyboard.press("Enter");
    await expect(page).toHaveURL(/\/w\/acme\/sql$/);
  });
});

test.describe("what the palette lists in a workspace", () => {
  const W = `/api/v1/w/${WORKSPACE.id}`;
  const ofQueries = (s: { path: string }) => s.path === `${W}/queries`;

  async function openPalette(page: Page, path: string, overrides: Overrides = {}) {
    const stubs = await stubApi(page, overrides);
    await page.goto(path);
    await stubs.settled();
    await stubs.idle();
    const before = stubs.sent.length;
    await page.keyboard.press("Control+k");
    const palette = page.getByRole("dialog", { name: "Search and commands" });
    await expect(palette.getByRole("combobox")).toBeFocused();
    return { stubs, palette, before };
  }

  test("nothing typed: the person's own recent queries, pages, then commands", async ({ page }) => {
    const { stubs, palette, before } = await openPalette(page, "/w/acme");
    await expect(palette.getByRole("presentation")).toHaveText(["Recent", "Pages", "Commands"]);
    await expect(
      palette.getByRole("option", { name: "-- Which devices reported late yesterday? Query" }),
    ).toBeVisible();
    const asked = stubs.sent.slice(before).filter(ofQueries);
    expect(asked).toHaveLength(1);
    await palette.getByRole("combobox").fill("late yesterday");
    await expect(palette.getByRole("option")).toHaveCount(1);
    await page.keyboard.press("Enter");
    await expect(page).toHaveURL(/\/w\/acme\/queries\/q_7f3a91$/);
  });

  test("typed, it asks once for the names, keeps what the page has loaded, and opens it", async ({ page }) => {
    const { stubs, palette } = await openPalette(page, "/w/acme/catalog");
    await expect(palette.getByRole("presentation").first()).toHaveText("Recent");
    const before = stubs.sent.length;
    await palette.getByRole("combobox").fill("main");
    await expect(palette.getByRole("option", { name: "main Catalog", exact: true })).toBeVisible();
    await stubs.idle();
    expect(stubs.sent.slice(before).map((s) => s.path)).toEqual(["/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/search"]);
    await palette.getByRole("option", { name: "main Catalog", exact: true }).click();
    await expect(palette).toBeHidden();
    await expect(page).toHaveURL(/\/w\/acme\/catalog\/main$/);
  });

  test("part of a name finds a table no page has read, and says that more match", async ({ page }) => {
    const { palette } = await openPalette(page, "/w/acme", searched(true, ["tbl_o", "table", "main.sales.order"]));
    await palette.getByRole("combobox").fill("sales.ord");
    await expect(palette.getByRole("option", { name: "main.sales.order Table", exact: true })).toBeVisible();
    await expect(palette.getByRole("status")).toHaveText("More names match. Type more to narrow the list.");
    await page.keyboard.press("Enter");
    await expect(page).toHaveURL(/\/w\/acme\/catalog\/main\/sales\/order$/);
  });

  test("a search that fails says so and leaves the commands", async ({ page }) => {
    const { palette } = await openPalette(page, "/w/acme", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/search": {
        status: 500,
        json: { error: { code: "internal", message: "internal", support_id: "stub-500" } },
      },
    });
    await palette.getByRole("combobox").fill("theme");
    await expect(palette.getByRole("status")).toHaveText("Names could not be searched. Type again to retry.");
    await expect(palette.getByRole("option", { name: "Theme: Dark" })).toBeVisible();
  });

  test("the code of the lists does not load: the commands are there and run", async ({ page }) => {
    const chunks = await refuseNewChunks(page);
    const stubs = await stubApi(page);
    await page.goto("/w/acme");
    await stubs.settled();
    // The person's own pages have the palette without the lists, so this loads the one and not the other.
    await page.getByRole("button", { name: /^Signed in as / }).click();
    await page.getByRole("menuitem", { name: "My profile" }).click();
    await expect(page).toHaveURL(/\/me$/);
    const palette = page.getByRole("dialog", { name: "Search and commands" });
    await page.keyboard.press("Control+k");
    await expect(palette.getByRole("combobox")).toBeFocused();
    await page.keyboard.press("Escape");
    await expect(palette).toBeHidden();
    await page.goBack();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText(/^Good (morning|afternoon|evening), Asha$/);
    chunks.failing = true;
    await page.keyboard.press("Control+k");
    await expect.poll(() => chunks.refused).toBeGreaterThan(0);
    await expect(palette.getByRole("presentation")).toHaveText(["Commands"]);
    await expect(page.getByRole("heading", NOT_LOADED)).toHaveCount(0);
    await palette.getByRole("combobox").fill("computes");
    await page.keyboard.press("Enter");
    await expect(page).toHaveURL(/\/w\/acme\/computes$/);
  });

  test("the recent queries do not load: the rest is there", async ({ page }) => {
    const { stubs, palette, before } = await openPalette(page, "/w/acme", {
      [`GET ${W}/queries`]: { status: 403, json: { error: { code: "PERMISSION_DENIED", message: "no" } } },
    });
    const asked = () => stubs.sent.slice(before).filter(ofQueries).length;
    await expect.poll(asked).toBeGreaterThan(0);
    await stubs.idle();
    await expect(palette.getByRole("presentation")).toHaveText(["Pages", "Commands"]);
  });

  test("outside a workspace it has commands only", async ({ page }) => {
    const { palette } = await openPalette(page, "/me");
    await expect(palette.getByRole("presentation")).toHaveText(["Commands"]);
  });
});
