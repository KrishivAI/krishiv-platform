// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The frame: the menu, the workspace / opens, and a workspace that cannot be opened.
import { expect, test, type Page, type Route } from "@playwright/test";
import { ME, nextPoll, type Overrides, PEOPLE, runningClock, stubApi, TEAMS, WORKSPACE, WORKSPACES } from "./stubs";
import { fitsEverywhere } from "./widths";

test("the menu shows only what the capability report names and this build has a page for", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.goto("/w/acme");
  await stubs.settled();
  const nav = page.getByRole("navigation", { name: "Workspace" });
  // The report also names jobs and pipelines, whose pages wait for the server or the engine: no entry.
  await expect(nav.getByRole("link")).toHaveText(["Home", "Data", "SQL", "Activity", "Settings"]);
  await expect(nav.getByRole("link", { name: "Home" })).toHaveAttribute("aria-current", "page");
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
  const SETTINGS = "/w/acme/settings";
  const settings = (page: Page) => page.getByRole("main");

  test("with one, the settings have no Workspaces, its pages are not found and the address still opens it", async ({
    page,
  }) => {
    const stubs = await stubApi(page, { [LIST]: ONE });
    await page.goto(SETTINGS);
    await expect(settings(page).getByRole("link", { name: "People" })).toBeVisible();
    // The list is answered: what is absent below is absent because of it.
    await stubs.idle();
    await expect(page.getByRole("link", { name: "Workspaces" })).toHaveCount(0);
    for (const path of ["/org/workspaces", PAGE]) {
      await page.goto(path);
      await expect(page.getByRole("heading", { level: 1 })).toHaveText("Not found");
    }
    await page.goto("/w/acme/catalog");
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Data");
    await stubs.idle();
    await expect(page).toHaveTitle("Catalog · Krishiv Console");
    await expect(page.getByRole("banner")).toContainText("Acme Data");
    await expect(page.locator("body")).not.toContainText(/\bacme\b/);
  });

  test("a role in two workspaces is counted while the list of workspaces is unread", async ({ page }) => {
    const workspaces = WORKSPACES.items.map(({ id, name }) => ({ id, name, role: "admin" }));
    // Not the caller: whose own two workspaces already say that there are several.
    const [, person] = PEOPLE.items;
    const [team] = TEAMS.items;
    if (!person || !team) throw new Error("the stubs hold a person and a team");
    await stubApi(page, {
      "GET /api/v1/org/people": { json: { items: [{ ...person, workspaces }] } },
      "GET /api/v1/org/teams": { json: { items: [{ ...team, workspaces }] } },
      [`GET /api/v1/org/teams/${team.id}`]: { json: { ...team, workspaces } },
    });
    const main = page.getByRole("main");
    const held = [main.getByRole("listitem").getByText("Admin, +1", { exact: true }), 1] as const;
    for (const [path, unread, named] of [
      ["/org/people", held, ["acme: Admin, +1"]],
      [`/org/teams/${team.id}`, [main.getByText(/^Role in /), 2] as const, ["Role in acme", "Role in beta"]],
    ] as const) {
      let release = () => {};
      const wait = new Promise<void>((r) => (release = r));
      const hold = async (route: Route) => {
        await wait;
        await route.fallback();
      };
      await page.route(/\/api\/v1\/org\/workspaces(\?|$)/, hold);
      await page.goto(path);
      await expect(unread[0]).toHaveCount(unread[1]);
      release();
      for (const text of named) await expect(main.getByText(text, { exact: true })).toBeVisible();
      await page.unroute(/\/api\/v1\/org\/workspaces(\?|$)/);
    }
  });

  test("with two, the settings have Workspaces and the names are shown", async ({ page }) => {
    await stubApi(page);
    await page.goto(SETTINGS);
    await settings(page).getByRole("link", { name: "Workspaces" }).click();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Workspaces");
    await expect(page.getByRole("main").getByRole("link", { name: "acme" })).toBeVisible();
    await page.goto("/w/acme/catalog");
    await expect(page).toHaveTitle("Catalog · acme · Krishiv Console");
    for (const width of [1280, 1000]) {
      await page.setViewportSize({ width, height: 800 });
      await expect(page.getByRole("banner").getByText("acme", { exact: true })).toBeVisible();
    }
  });

  test("a list with a next page, or one that cannot be read, hides nothing", async ({ page }) => {
    const overrides: Overrides = {
      [LIST]: {
        json: (params: URLSearchParams) =>
          params.get("page_token") === "p2" ? { items: [] } : { items: [WORKSPACE], next_page_token: "p2" },
      },
    };
    await stubApi(page, overrides);
    await page.goto(SETTINGS);
    await expect(settings(page).getByRole("link", { name: "Workspaces" })).toBeVisible();
    // Without the list no workspace opens; the organization's own page does.
    overrides[LIST] = { status: 403, json: {} };
    await page.goto("/org");
    await expect(settings(page).getByRole("link", { name: "Workspaces" })).toBeVisible();
    await page.goto("/org/people");
    await expect(page.getByRole("list", { name: "People" }).getByText("acme: Admin")).toBeVisible();
  });
});
