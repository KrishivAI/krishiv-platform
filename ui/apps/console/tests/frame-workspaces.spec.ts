// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The frame: the menu, the workspace / opens, and a workspace that cannot be opened.
import { expect, test } from "@playwright/test";
import { ME, nextPoll, type Overrides, runningClock, stubApi, WORKSPACE, WORKSPACES } from "./stubs";
import { fitsEverywhere } from "./widths";

test("the menu shows only what the capability report names and this build has a page for", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.goto("/w/acme");
  await stubs.settled();
  const nav = page.getByRole("navigation", { name: "Workspace" });
  // The report also names pipelines (no page in this build) and jobs (no routes in the server yet): no entry.
  await expect(nav.getByRole("link")).toHaveText([
    "Home",
    "Catalog",
    "SQL",
    "Files",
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
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("acme is still being created");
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
});

test("a workspace the person cannot see is not found", async ({ page }) => {
  await stubApi(page);
  await page.goto("/w/hidden");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Not found");
});
