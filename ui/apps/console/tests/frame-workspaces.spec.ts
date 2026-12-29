// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The frame: the menu, the workspace / opens, and a workspace that cannot be opened.
import { ACCESS_REQUESTS_SERVED } from "../src/lib/requests/served.ts";
import { expect, test, type Page, type Route } from "@playwright/test";
import { ME, nextPoll, type Overrides, PEOPLE, runningClock, stubApi, TEAMS, WORKSPACE, WORKSPACES } from "./stubs";
import { fitsEverywhere } from "./widths";

test("the menu shows only what the capability report names and this build has a page for", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.goto("/w/acme");
  await stubs.settled();
  const nav = page.getByRole("navigation", { name: "Workspace" });
  // The report also names jobs and pipelines, whose pages wait for the server or the engine: no entry.
  await expect(nav.getByRole("link")).toHaveText([
    "Home",
    "Catalog",
    "SQL",
    "Files",
    "Activity",
    "Computes",
    ...(ACCESS_REQUESTS_SERVED ? ["Requests"] : []),
    "Admin",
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
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("The workspace is still being created");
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

  test("when the workspaces cannot be read, the card says so and Try again reads them again", async ({ page }) => {
    const overrides: Overrides = {
      [LIST]: { status: 503, json: { error: { code: "unavailable", message: "Not available.", request_id: "r" } } },
    };
    await stubApi(page, overrides);
    await page.goto("/");
    const card = page.getByRole("main");
    await expect(card.getByRole("alert")).toContainText("Not available.", { timeout: 15_000 });
    overrides[LIST] = { json: { items: [acme] } };
    await card.getByRole("button", { name: "Try again" }).click();
    await expect(page).toHaveURL(/\/w\/acme$/);
  });

  test("with none, an organization admin is sent to Workspaces and a member to their admin", async ({ page }) => {
    const overrides: Overrides = { [LIST]: { json: { items: [] } } };
    await stubApi(page, overrides);
    await page.goto("/");
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("No workspace yet");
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

  test("the same role in two workspaces is listed twice while the list of workspaces is unread", async ({ page }) => {
    const workspaces = WORKSPACES.items.map(({ id, name }) => ({ id, name, role: "admin" }));
    const [person] = PEOPLE.items;
    const [team] = TEAMS.items;
    if (!person || !team) throw new Error("the stubs hold a person and a team");
    await stubApi(page, {
      "GET /api/v1/org/people": { json: { items: [{ ...person, workspaces }] } },
      "GET /api/v1/org/teams": { json: { items: [{ ...team, workspaces }] } },
      [`GET /api/v1/org/teams/${team.id}`]: { json: { ...team, workspaces } },
    });
    for (const path of ["/org/people", "/org/teams", `/org/teams/${team.id}`]) {
      let release = () => {};
      const held = new Promise<void>((r) => (release = r));
      const hold = async (route: Route) => {
        await held;
        await route.fallback();
      };
      await page.route(/\/api\/v1\/org\/workspaces(\?|$)/, hold);
      await page.goto(path);
      const main = page.getByRole("main");
      await expect(main.getByRole("listitem").getByText("Admin", { exact: true })).toHaveCount(2);
      release();
      await expect(main.getByText("acme: Admin", { exact: true })).toBeVisible();
      await expect(main.getByText("beta: Admin", { exact: true })).toBeVisible();
      await page.unroute(/\/api\/v1\/org\/workspaces(\?|$)/);
    }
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
