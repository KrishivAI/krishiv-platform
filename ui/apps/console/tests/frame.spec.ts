// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The frame: the menu from the capability report, the Admin and `/me` areas, the palette (Ctrl K and /), the
// drawer under 768 px, the theme saved with If-Match, sign-out, a 401 going to /login?next=, and a missing chunk
// reloading the page once.
import { expect, test, type Page, type Request } from "@playwright/test";
import { BACKUPS_SERVED } from "../src/lib/org/served";
import { answerWith, CHALLENGE, ENROLLED, standInPasskey } from "./auth-helpers";
import { NOT_LOADED, refuseNewChunks } from "./chunks";
import {
  ME,
  nextPoll,
  type Overrides,
  runningClock,
  searched,
  stubApi,
  WORKSPACE,
  WORKSPACES,
  WS_MEMBERS,
} from "./stubs";
import { fitsEverywhere } from "./widths";

test("the menu shows only what the capability report names and this build has a page for", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.goto("/w/acme");
  await stubs.settled();
  const nav = page.getByRole("navigation", { name: "Workspace" });
  // The report also names files and pipelines (no page in this build) and jobs (no routes in the server yet): no entry.
  await expect(nav.getByRole("link")).toHaveText([
    "Home",
    "Catalog",
    "SQL",
    "Activity",
    "Computes",
    "Access",
    "Settings",
  ]);
  await expect(nav.getByRole("link", { name: "Home" })).toHaveAttribute("aria-current", "page");
  // The top bar cuts a long name; its title holds the whole one.
  await expect(page.locator(".k-ws").first()).toHaveAttribute("title", "acme");
  await page.getByRole("button", { name: "New" }).click();
  await expect(page.getByRole("menuitem")).toHaveText(["Query", "Load data"]);
});

test("/ opens the workspace used last", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.addInitScript(() => localStorage.setItem("krishiv.lastWorkspace", "beta"));
  await page.goto("/");
  await expect(page).toHaveURL(/\/w\/beta$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(/^Good (morning|afternoon|evening), Asha$/);
  await expect
    .poll(() => stubs.sent.map((s) => s.path))
    .toContain("/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37c/me/capabilities");
});

test.describe("/ and workspaces that cannot be opened yet", () => {
  const LIST = "GET /api/v1/org/workspaces";
  const RETRY = `/api/v1/org/workspaces/${WORKSPACE.id}:retry`;
  const [acme, beta] = WORKSPACES.items;
  const CREATING = { json: { items: [{ ...acme, state: "creating" }] } };
  const MEMBER: Overrides = { "GET /api/v1/me": { json: { ...ME, organization_admin: false } } };

  test("a workspace that is ready is opened, not the one used last that is still being created", async ({ page }) => {
    await stubApi(page, { [LIST]: { json: { items: [{ ...acme, state: "creating" }, beta] } } });
    await page.addInitScript(() => localStorage.setItem("krishiv.lastWorkspace", "acme"));
    await page.goto("/");
    await expect(page).toHaveURL(/\/w\/beta$/);
  });

  test("the only one is waited for and opened once it is ready", async ({ page }) => {
    await runningClock(page);
    const overrides: Overrides = { ...MEMBER, [LIST]: CREATING };
    await stubApi(page, overrides);
    await page.goto("/");
    await expect(page.getByText("The workspace is still being created")).toBeVisible();
    await expect(page.getByRole("button", { name: "Start again" })).toHaveCount(0);
    await expect(page).toHaveURL(/\/$/);
    overrides[LIST] = { json: { items: [acme] } };
    await nextPoll(page);
    await expect(page).toHaveURL(/\/w\/acme$/);
  });

  test("an organization admin starts the creation again, and is told when it is still running", async ({ page }) => {
    const overrides: Overrides = {
      [LIST]: CREATING,
      [`POST ${RETRY}`]: {
        status: 409,
        json: { error: { code: "not_ready", message: "The workspace is still being created.", request_id: "r" } },
      },
    };
    const stubs = await stubApi(page, overrides);
    await page.goto("/");
    const again = page.getByRole("button", { name: "Start again" });
    await again.click();
    await expect(page.getByRole("status")).toHaveText("The creation is still running. Wait a little longer.");
    overrides[`POST ${RETRY}`] = { status: 202, json: { operation_id: "op_01jde6x3rgf8xsrbaebxn7q37z" } };
    await again.click();
    await expect(page.getByRole("status")).toHaveText("Started again.");
    expect(stubs.sent.filter((s) => s.method === "POST" && s.path === RETRY)).toHaveLength(2);
    await fitsEverywhere(page, page.getByRole("main"));
  });

  test("with none, an organization admin is sent to Workspaces and a member to their admin", async ({ page }) => {
    const overrides: Overrides = { [LIST]: { json: { items: [] } } };
    await stubApi(page, overrides);
    await page.goto("/");
    await expect(page.getByRole("link", { name: "Open Workspaces" })).toHaveAttribute("href", "/org/workspaces");
    Object.assign(overrides, MEMBER);
    await page.reload();
    await expect(page.getByText("Ask your Krishiv admin to add you to one.")).toBeVisible();
    await expect(page.getByRole("link", { name: "Open Workspaces" })).toHaveCount(0);
  });

  test("with only a deleted one, an organization admin can open Workspaces to make another", async ({ page }) => {
    await stubApi(page, { [LIST]: { json: { items: [{ ...acme, state: "deleted" }] } } });
    await page.goto("/");
    await page.getByRole("link", { name: "Open Workspaces" }).click();
    await expect(page).toHaveURL(/\/org\/workspaces$/);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Workspaces");
  });
});

test("a workspace the person cannot see is not found", async ({ page }) => {
  await stubApi(page);
  await page.goto("/w/hidden");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Not found");
});

test.describe("the Admin area", () => {
  const NOT_ADMIN: Overrides = { "GET /api/v1/me": { json: { ...ME, organization_admin: false } } };

  test("/org opens People for an organization administrator, under the Admin menu and header", async ({ page }) => {
    const stubs = await stubApi(page);
    await page.goto("/org");
    await expect(page).toHaveURL(/\/org\/people$/);
    await expect(page).toHaveTitle("People · Admin · Krishiv Console");
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("People");
    const nav = page.getByRole("navigation", { name: "Admin" });
    await expect(nav.getByRole("link")).toHaveText([
      "People",
      "Teams",
      "Service principals",
      "Agents",
      "Sign-in",
      "Workspaces",
      "Settings",
      "Quotas",
      "Feature flags",
      "Audit",
      "System health",
    ]);
    await expect(nav.getByRole("link", { name: "People" })).toHaveAttribute("aria-current", "page");
    const header = page.getByRole("banner");
    await expect(header.getByText("Admin · Acme Data", { exact: true })).toBeVisible();
    // No search, compute picker or "+ New": the user menu only.
    await expect(header.getByRole("button")).toHaveCount(1);
    await expect(header.getByRole("button", { name: "Signed in as Asha Rao. Profile and sign out" })).toBeVisible();
    expect(stubs.sent.some((s) => s.path.endsWith("/me/capabilities"))).toBe(false);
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

  test("Back leads to the workspace used last", async ({ page }) => {
    await stubApi(page);
    await page.addInitScript(() => localStorage.setItem("krishiv.lastWorkspace", "beta"));
    await page.goto("/org/people");
    await page.getByRole("link", { name: "Back to beta" }).click();
    await expect(page).toHaveURL(/\/w\/beta$/);
  });

  test("Back leads to the first workspace when the last one is gone, and is absent without any", async ({ page }) => {
    const overrides: Overrides = {};
    await stubApi(page, overrides);
    await page.addInitScript(() => localStorage.setItem("krishiv.lastWorkspace", "deleted"));
    await page.goto("/org/people");
    await expect(page.getByRole("link", { name: "Back to acme" })).toHaveAttribute("href", "/w/acme");
    overrides["GET /api/v1/org/workspaces"] = { json: { items: [] } };
    await page.reload();
    await expect(page.getByText("Admin · Acme Data", { exact: true })).toBeVisible();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("People");
    await expect(page.getByRole("link", { name: /^Back to/ })).toHaveCount(0);
  });

  test("without the organization's name the header says Admin", async ({ page }) => {
    const stubs = await stubApi(page, { "GET /api/v1/org": { status: 404, json: {} } });
    await page.goto("/org/people");
    await stubs.settled();
    await expect(page.getByRole("banner").getByText("Admin", { exact: true })).toBeVisible();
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

  test("the user menu leads to Admin, for organization administrators only", async ({ page }) => {
    const overrides: Overrides = {};
    const stubs = await stubApi(page, overrides);
    const entry = page.getByRole("menuitem", { name: "Admin", exact: true });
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
  test("/me leads back to the workspace used last, and keeps its palette", async ({ page }) => {
    await stubApi(page);
    await page.addInitScript(() => localStorage.setItem("krishiv.lastWorkspace", "beta"));
    await page.goto("/me");
    const header = page.getByRole("banner");
    await expect(header.getByRole("link", { name: "Back to beta" })).toHaveAttribute("href", "/w/beta");
    await expect(header.getByRole("button", { name: "Go to a page or run a command" })).toBeVisible();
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
    await page.getByRole("button", { name: "Go to a page or run a command" }).click();
    const palette = page.getByRole("dialog", { name: "Search and commands" });
    await fitsEverywhere(page, palette, { modal: true });
    await palette.getByRole("combobox").fill("tokens");
    await expect(palette.getByRole("option")).toHaveText(["Go to My tokens"]);
    expect(stubs.sent.some((s) => s.path.endsWith("/search"))).toBe(false);
  });
});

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
    await page.goto("/w/acme/computes");
    await stubs.settled();
    await page.goto("/w/acme");
    await expect(page.getByRole("heading", { level: 1 })).toHaveText(/^Good (morning|afternoon|evening), Asha$/);
    chunks.failing = true;
    await page.keyboard.press("Control+k");
    await expect(page.getByRole("heading", NOT_LOADED)).toBeVisible();
    await page.getByRole("navigation").getByRole("link", { name: "Computes" }).click();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Computes");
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

test.describe("one workspace or several", () => {
  const LIST = "GET /api/v1/org/workspaces";
  const ONE = { json: { items: [WORKSPACE] } };
  const PAGE = `/org/workspaces/${WORKSPACE.id}`;
  const admin = (page: Page) => page.getByRole("navigation", { name: "Admin" });

  test("with one, Admin has no Workspaces, its pages are not found and the address still opens it", async ({
    page,
  }) => {
    const stubs = await stubApi(page, { [LIST]: ONE });
    await page.goto("/org/people");
    await expect(admin(page).getByRole("link", { name: "People" })).toBeVisible();
    // The list is answered: what is absent below is absent because of it.
    await stubs.idle();
    await expect(page.getByRole("link", { name: "Back to the workspace" })).toHaveAttribute("href", "/w/acme");
    await expect(page.getByRole("link", { name: "Workspaces" })).toHaveCount(0);
    for (const path of ["/org/workspaces", PAGE]) {
      await page.goto(path);
      await expect(page.getByRole("heading", { level: 1 })).toHaveText("Not found");
    }
    await page.goto("/w/acme/catalog");
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Catalog");
    await stubs.idle();
    await expect(page).toHaveTitle("Catalog · Krishiv Console");
    await expect(page.getByRole("banner").getByText("acme")).toHaveCount(0);
    await expect(page.locator("#k-nav").getByText("acme")).toHaveCount(0);
  });

  test("with two, Admin has Workspaces and the names are shown", async ({ page }) => {
    await stubApi(page);
    await page.goto("/org/people");
    await admin(page).getByRole("link", { name: "Workspaces" }).click();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Workspaces");
    await expect(page.getByRole("main").getByRole("link", { name: "acme" })).toBeVisible();
    await page.goto("/w/acme/catalog");
    await expect(page).toHaveTitle("Catalog · acme · Krishiv Console");
    // From 1280 px the side menu names it, under that the top bar.
    await expect(page.locator("#k-nav").getByText("acme", { exact: true })).toBeVisible();
    await page.setViewportSize({ width: 1000, height: 800 });
    await expect(page.getByRole("banner").getByText("acme", { exact: true })).toBeVisible();
  });

  test("a list with a next page, or one that cannot be read, hides nothing", async ({ page }) => {
    const overrides: Overrides = { [LIST]: { json: { items: [WORKSPACE], next_page_token: "p2" } } };
    await stubApi(page, overrides);
    await page.goto("/org/people");
    await expect(admin(page).getByRole("link", { name: "Workspaces" })).toBeVisible();
    overrides[LIST] = { status: 403, json: {} };
    await page.reload();
    await expect(admin(page).getByRole("link", { name: "Workspaces" })).toBeVisible();
    await expect(page.getByRole("columnheader", { name: "Workspaces" })).toBeVisible();
  });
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

for (const [item, path] of [
  ["Sign out", "/api/v1/auth/sign-out"],
  ["Sign out everywhere", "/api/v1/me/sessions:revoke-all"],
] as const) {
  test(`${item} posts ${path} and goes to the sign-in page`, async ({ page }) => {
    const stubs = await stubApi(page);
    await page.goto("/w/acme");
    await stubs.settled();
    await page.getByRole("button", { name: /^Signed in as Asha Rao/ }).click();
    await page.getByRole("menuitem", { name: item, exact: true }).click();
    await expect(page).toHaveURL(/\/login$/);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Sign in");
    expect(stubs.sent.filter((s) => s.method === "POST").map((s) => s.path)).toEqual([path]);
  });
}

test("a sign-out the server did not finish stays, says so and quotes the support id", async ({ page }) => {
  const stubs = await stubApi(page, {
    "POST /api/v1/auth/sign-out": {
      status: 500,
      json: { error: { code: "internal", message: "failed", support_id: "s-500" } },
    },
  });
  await page.goto("/w/acme");
  await stubs.settled();
  await page.getByRole("button", { name: /^Signed in as Asha Rao/ }).click();
  await page.getByRole("menuitem", { name: "Sign out", exact: true }).click();
  const alert = page.getByRole("alert");
  await expect(alert).toContainText("Sign-out did not finish: you are still signed in. Try again.");
  await expect(alert).toContainText("s-500");
  await expect(page).toHaveURL(/\/w\/acme$/);
});

test("a sign-out answered 401 (no session left) goes to the sign-in page", async ({ page }) => {
  const stubs = await stubApi(page, {
    "POST /api/v1/auth/sign-out": { status: 401, json: { error: { code: "KRISHIV_UNAUTHENTICATED", message: "x" } } },
  });
  await page.goto("/w/acme");
  await stubs.settled();
  await page.getByRole("button", { name: /^Signed in as Asha Rao/ }).click();
  await page.getByRole("menuitem", { name: "Sign out", exact: true }).click();
  await expect(page).toHaveURL(/\/login$/);
});

test("a 401 goes to /login with the page as next", async ({ page }) => {
  await stubApi(page, {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
      status: 401,
      json: { error: { code: "KRISHIV_UNAUTHENTICATED", message: "signed out", support_id: "s-401" } },
    },
  });
  await page.goto("/w/acme?tab=x");
  await expect(page).toHaveURL(/\/login\?next=%2Fw%2Facme%3Ftab%3Dx$/);
});

test("a restricted session's 403 opens the enrolment, then the page it came for", async ({ page }) => {
  const restricted: Overrides = {
    "GET /api/v1/org/workspaces": {
      status: 403,
      json: {
        error: {
          code: "permission_denied",
          class: "KRISHIV_SECOND_FACTOR_REQUIRED",
          message: "enrol first",
          support_id: "s-403",
        },
      },
    },
  };
  await standInPasskey(page);
  await stubApi(page, restricted);
  await answerWith(page, "POST", "/api/v1/me/credentials/passkey:begin", {
    json: CHALLENGE({
      challenge: "Y2hhbGxlbmdl",
      rp: { name: "Krishiv" },
      user: { id: "dQ", name: "m", displayName: "m" },
      pubKeyCredParams: [{ type: "public-key", alg: -7 }],
    }),
  });
  await answerWith(page, "POST", "/api/v1/me/credentials/passkey:finish", { status: 201, json: ENROLLED("passkey") });
  await page.goto("/w/acme?tab=x");
  await expect(page).toHaveURL(/\/enrol\?next=%2Fw%2Facme%3Ftab%3Dx$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Set up two-step sign-in");
  // Enrolled, the session is full: the workspaces answer again.
  delete restricted["GET /api/v1/org/workspaces"];
  await page.getByRole("button", { name: "Add passkey" }).click();
  await expect(page).toHaveURL(/\/w\/acme\?tab=x$/);
});

/**
 * Opens /w/acme, then a release replaces the files: every page chunk it has not loaded answers 404. With
 * `fixed`, the new files are there once the page loads from the server again (a real release); without, they
 * stay missing.
 */
async function replaceRelease(page: Page, fixed: boolean) {
  const stubs = await stubApi(page);
  const seen = new Set<string>();
  const record = (r: Request) => seen.add(r.url());
  page.on("request", record);
  await page.goto("/w/acme");
  await stubs.settled();
  page.off("request", record);
  const loaded = new Set(seen);
  const documents: string[] = [];
  page.on("request", (r) => {
    if (r.resourceType() === "document") documents.push(new URL(r.url()).pathname);
  });
  await page.route("**/_app/immutable/nodes/**", (route) => {
    if (loaded.has(route.request().url()) || (fixed && documents.length > 0)) return route.fallback();
    return route.fulfill({ status: 404, body: "" });
  });
  // A client navigation to a page whose chunk was not loaded: a link the router follows in the page.
  await page.evaluate(() => {
    const a = document.createElement("a");
    a.href = "/device?code=WDJB-MJHT";
    a.textContent = "device";
    document.body.append(a);
    a.click();
  });
  return documents;
}

test("resting the pointer on a link whose page is missing leaves the open page as it is", async ({ page }) => {
  const chunks = await refuseNewChunks(page);
  const stubs = await stubApi(page);
  await page.goto("/w/acme");
  await stubs.settled();
  const documents: string[] = [];
  page.on("request", (r) => {
    if (r.resourceType() === "document") documents.push(new URL(r.url()).pathname);
  });
  chunks.failing = true;
  const link = page.getByRole("main").getByRole("link", { name: "New query" });
  await link.hover();
  await expect.poll(() => chunks.refused).toBeGreaterThan(0);
  await stubs.idle();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(/^Good (morning|afternoon|evening), Asha$/);
  expect(documents).toEqual([]);
  // The new files are there: the click asks for them again and opens the page.
  chunks.failing = false;
  await link.click();
  await expect(page).toHaveURL(/\/w\/acme\/sql$/);
  await expect(page.getByRole("heading", { level: 1 })).not.toHaveText("Something went wrong");
});

test("a missing chunk loads the page being opened from the server, once", async ({ page }) => {
  const documents = await replaceRelease(page, true);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Confirm the sign-in from your terminal");
  expect(documents).toEqual(["/device"]);
});

test("a chunk still missing after that one load shows the error page, with no development build named", async ({
  page,
}) => {
  const documents = await replaceRelease(page, false);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Something went wrong");
  await expect(
    page.getByText("This page did not load. Reload it, or go back to the start page.", { exact: true }),
  ).toBeVisible();
  // The test build is `0.0.0-dev` (vite.config.ts): a development build is never named to a person.
  await expect(page.locator("main")).not.toContainText("dev");
  await expect(page.locator("main")).not.toContainText("Version");
  expect(documents).toEqual(["/device"]);
});

// A server that does not serve the capability report or a page's read (it answers 404): the workspace list decides
// whether the workspace exists, and a read it does not serve says "Not available yet", never "Not found".
const NOT_SERVED = { status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "not found" } } };

test("a listed workspace whose capability read answers 404 shows the frame with the whole menu", async ({ page }) => {
  await stubApi(page, { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": NOT_SERVED });
  await page.goto("/w/acme");
  const nav = page.getByRole("navigation", { name: "Workspace" });
  await expect(nav.getByRole("link", { name: "Computes" })).toBeVisible({ timeout: 15_000 });
  await expect(nav.getByRole("link", { name: "Settings" })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Not found" })).toHaveCount(0);
});

test("a workspace the list does not name is still Not found when its capability read answers 404", async ({ page }) => {
  await stubApi(page, { "GET /api/v1/w/ghost/me/capabilities": NOT_SERVED });
  await page.goto("/w/ghost");
  await expect(page.getByRole("heading", { name: "Not found" })).toBeVisible({ timeout: 15_000 });
});

test("a page read the server does not serve says it is not available yet, with a way back", async ({ page }) => {
  await stubApi(page, {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": NOT_SERVED,
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/members": NOT_SERVED,
  });
  await page.goto("/w/acme/access");
  await expect(page.getByText("Not available yet", { exact: true }).first()).toBeVisible({ timeout: 15_000 });
  await expect(page.getByRole("heading", { name: "Not found" })).toHaveCount(0);
  const state = page.getByRole("alert").filter({ hasText: "Not available yet" }).first();
  await expect(state.getByRole("button", { name: "Try again" })).toHaveCount(0);
  await expect(state.getByRole("link", { name: "Go to the start page" })).toBeVisible();
});

test("a page opened with no connection says so, inside the console", async ({ page, context }) => {
  const stubs = await stubApi(page);
  const chunks = await refuseNewChunks(page);
  await page.goto("/w/acme");
  await stubs.settled();
  chunks.failing = true;
  await context.setOffline(true);
  await page.getByRole("navigation", { name: "Workspace" }).getByRole("link", { name: "Computes" }).click();
  await expect(page.getByRole("heading", { level: 1, name: "Something went wrong" })).toBeVisible();
  await expect(page.getByText("You are offline. Check your connection, then reload this page.")).toBeVisible();
  await expect(page.getByRole("link", { name: "Go to the start page" })).toBeVisible();
});

test("a read that got no answer says to check the connection; a long wait is in minutes", async ({ page }) => {
  await stubApi(page);
  await page.route(/\/api\/v1\/org\/teams/, (route) => route.abort());
  await page.goto("/org/teams");
  const state = page.getByRole("alert").filter({ hasText: "Something went wrong" });
  await expect(state).toContainText("This could not load. Check your connection, then try again.", { timeout: 30_000 });
  await expect(state.getByRole("button", { name: "Try again" })).toBeVisible();
  await page.route(/\/api\/v1\/org\/people/, (route) =>
    route.fulfill({
      status: 429,
      headers: { "Retry-After": "600" },
      json: { error: { code: "rate_limited", class: "KRISHIV_RATE_LIMITED", message: "Too many requests." } },
    }),
  );
  await page.goto("/org/people");
  const limited = page.getByRole("alert").filter({ hasText: "Too many requests" });
  await expect(limited).toContainText("Try again in 10 minutes.", { timeout: 30_000 });
  await expect(limited).not.toContainText("KRISHIV_RATE_LIMITED");
});

test("organization and /me reads the server does not serve say not available yet (rc.1 audit)", async ({ page }) => {
  await stubApi(page, {
    "GET /api/v1/org/people": NOT_SERVED,
    "GET /api/v1/org/teams": NOT_SERVED,
    "GET /api/v1/org/service-principals": NOT_SERVED,
    "GET /api/v1/org/agents": NOT_SERVED,
    "GET /api/v1/org/workspaces": NOT_SERVED,
    "GET /api/v1/org/flags": NOT_SERVED,
    "GET /api/v1/org/audit": NOT_SERVED,
    "GET /api/v1/org/system/health": NOT_SERVED,
    "GET /api/v1/org/quotas": NOT_SERVED,
    "GET /api/v1/org/system/backup-schedule": NOT_SERVED,
    "GET /api/v1/org/system/backups": NOT_SERVED,
    "GET /api/v1/org": NOT_SERVED,
    "GET /api/v1/me/credentials": NOT_SERVED,
    "GET /api/v1/me/sessions": NOT_SERVED,
  });
  await page.route(/\/api\/v1\/org\/settings\//, (route) => route.fulfill(NOT_SERVED));
  for (const path of [
    "/org/people",
    "/org/teams",
    "/org/service-principals",
    "/org/agents",
    "/org/sign-in",
    "/org/workspaces",
    "/org/settings",
    "/org/quotas",
    "/org/flags",
    "/org/audit",
    "/org/system",
    ...(BACKUPS_SERVED ? ["/org/system/backups"] : []),
    "/me",
  ]) {
    await page.goto(path);
    await expect(page.getByText("Not available yet", { exact: true }).first(), path).toBeVisible({ timeout: 15_000 });
    await expect(page.getByText("Something went wrong"), path).toHaveCount(0);
  }
});

test("no page asks for an events stream, and none says it is reconnecting", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.goto("/w/acme/computes");
  await stubs.settled();
  expect(stubs.sent.filter((s) => s.path.endsWith("/events"))).toEqual([]);
  await expect(page.getByText(/Reconnecting/)).toHaveCount(0);
});

test("an action that answers 404 keeps its own words, not the not-available-yet text", async ({ page }) => {
  await stubApi(page, {
    [`PUT /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/role-bindings/${WS_MEMBERS.items.find((x) => x.name === "data-eng")?.id}`]:
      NOT_SERVED,
  });
  await page.goto("/w/acme/access?tab=groups");
  await page.getByRole("combobox", { name: "Role of data-eng" }).selectOption("viewer", { timeout: 15_000 });
  await expect(page.getByText(/The role of data-eng was not changed/)).toBeVisible();
  await expect(page.getByText("Not available yet", { exact: true })).toHaveCount(0);
});

test("Access, Settings and Queries render and ask the server for themselves when the capability read answers 404", async ({
  page,
}) => {
  const report = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities";
  const stubs = await stubApi(page, { [`GET ${report}`]: NOT_SERVED });
  for (const path of ["access", "settings", "queries"]) {
    const before = stubs.sent.length;
    await page.goto(`/w/acme/${path}`);
    await expect(page.getByRole("navigation", { name: "Workspace" }).getByRole("link", { name: "Home" })).toBeVisible({
      timeout: 15_000,
    });
    await expect(page.getByRole("heading", { name: "Not found" })).toHaveCount(0);
    await expect(page.getByText("Not available yet", { exact: true })).toHaveCount(0);
    // The page settles: a failed report is not asked for again and again.
    await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
    await stubs.idle();
    expect(stubs.sent.slice(before).filter((s) => s.path === report).length, path).toBeLessThanOrEqual(3);
  }
});

test("a workspace opened by its name is asked for by its id, the only form the server takes", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.goto("/w/acme/computes");
  await stubs.settled();
  const inWorkspace = stubs.sent.filter((s) => /^\/api\/v1\/w\//.test(s.path));
  expect(inWorkspace.length).toBeGreaterThan(0);
  expect(inWorkspace.filter((s) => !s.path.startsWith(`/api/v1/w/${WORKSPACE.id}/`)).map((s) => s.path)).toEqual([]);
});

test("a workspace opened by its id shows the workspace, not Not found", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.goto(`/w/${WORKSPACE.id}/computes`);
  await stubs.idle();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Computes");
});
