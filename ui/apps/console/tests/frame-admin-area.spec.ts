// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Settings: one list of pages for who administers the workspace, the organization or both, each with one line on how
// it stands, and the organization's name, the default compute and the compute for agents changed in place.
import { expect, type Page, test } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import {
  AGENT_SETTINGS,
  CAPABILITIES,
  COMPUTES,
  ME,
  NOW,
  ORGANIZATION,
  type Overrides,
  OVERVIEW,
  stubApi,
  WORKSPACE,
} from "./stubs";
import { fitsEverywhere } from "./widths";

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const ONE: Overrides = { "GET /api/v1/org/workspaces": { json: { items: [WORKSPACE] } } };
const pages = (...ids: string[]): Overrides => ({
  [`GET ${W}/me/capabilities`]: { json: { ...CAPABILITIES, pages: ids } },
});
const person = (organization_admin: boolean): Overrides => ({
  "GET /api/v1/me": { json: { ...ME, organization_admin } },
});
const WORK = ["home", "catalog", "sql", "files", "jobs", "pipelines", "computes", "queries"];
const ADMIN = pages(...WORK, "access", "usage", "audit", "settings");
const MEMBER = pages(...WORK, "approvals");

const OWN = ["People", "Computes", "Usage", "Audit log"];
const PAGES = ["People", "Service accounts", "Sign-in", "Computes", "Usage", "Audit log", "System"];
const ALL = ["Email", ...PAGES];

const main = (page: Page) => page.getByRole("main");
const part = (page: Page, name: string) =>
  main(page)
    .locator("section")
    .filter({ has: page.getByRole("heading", { level: 2, name, exact: true }) });
const row = (page: Page, name: string) =>
  main(page)
    .getByRole("listitem")
    .filter({ has: page.getByText(name, { exact: true }) });
const workspaceMenu = (page: Page) => page.getByRole("navigation", { name: "Workspace", exact: true });

async function open(page: Page, overrides: Overrides = {}, path = "/w/acme/settings") {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.idle();
  return stubs;
}
/** The links of the organization's own part and the pages listed under "Access" and "Running". */
async function lists(page: Page, names: readonly string[]) {
  await expect(main(page).locator(".cols").getByRole("link")).toHaveText([...names]);
}

test("an administrator opens every page from one list, and Settings stays marked on each", async ({ page }) => {
  const stubs = await open(page, { ...ONE, ...ADMIN }, "/w/acme");
  await workspaceMenu(page).getByRole("link", { name: "Settings", exact: true }).click();
  await expect(page).toHaveURL(/\/w\/acme\/settings$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Settings");
  await lists(page, ALL);
  // The pages are listed here only: no second menu beside them.
  await expect(page.getByRole("navigation", { name: "Settings", exact: true })).toHaveCount(0);
  for (const [name, at] of [
    ["People", "/org/people"],
    ["Computes", "/w/acme/computes"],
    ["System", "/org/system"],
  ] as const) {
    await page.goto("/w/acme/settings");
    await stubs.idle();
    await main(page).locator(".cols").getByRole("link", { name, exact: true }).click();
    await expect(page).toHaveURL(at);
    await expect(workspaceMenu(page).getByRole("link", { name: "Settings" })).toHaveAttribute("aria-current", "page");
    await expect(workspaceMenu(page).getByRole("link", { name: "Home" })).toHaveAttribute("href", "/w/acme");
  }
});

test("each page has one line on how it stands", async ({ page }) => {
  await open(page, { ...ONE, ...ADMIN });
  await expect(row(page, "Name")).toContainText(ORGANIZATION.name);
  await expect(row(page, "People")).toContainText("41 people");
  await expect(row(page, "Sign-in")).toContainText("Password and a second step");
  await expect(row(page, "Computes")).toContainText(/\d+ running/);
  await expect(row(page, "Usage")).toContainText(/ in [A-Z][a-z]+/);
});

test("a line that cannot be read says so, and its page opens all the same", async ({ page }) => {
  await open(page, {
    ...ONE,
    ...ADMIN,
    "GET /api/v1/org/overview": { status: 503, json: ERROR("unavailable") },
  });
  await expect(row(page, "People")).toContainText("Could not be read", { timeout: 15_000 });
  await lists(page, ALL);
  await row(page, "People").getByRole("link").click();
  await expect(page).toHaveURL(/\/org\/people$/);
});

test("who administers only the workspace has its pages, and nothing of the organization is read", async ({ page }) => {
  const stubs = await open(page, { ...ONE, ...ADMIN, ...person(false) });
  await lists(page, OWN);
  await expect(row(page, "People").getByRole("link")).toHaveAttribute("href", "/w/acme/access");
  await expect(row(page, "Name")).toHaveCount(0);
  await expect(row(page, "Default compute")).toBeVisible();
  // The organization's name and the workspaces, which every member may read.
  const read = stubs.sent.map((s) => s.path).filter((p) => p.startsWith("/api/v1/org"));
  expect(read.filter((p) => p !== "/api/v1/org" && !p.startsWith("/api/v1/org/workspaces"))).toEqual([]);
});

for (const [edition, workspaces] of [
  ["one workspace", ONE],
  ["several workspaces", {}],
] as const)
  test(`a member's settings hold the computes only, with ${edition}`, async ({ page }) => {
    await open(page, { ...workspaces, ...MEMBER, ...person(false) }, "/w/acme");
    const menu = workspaceMenu(page);
    // What waits for an answer stays in reach.
    await expect(menu.getByRole("link")).toContainText(["Home", "Data", "SQL", "Activity", "Settings"]);
    await expect(menu.getByRole("link")).toHaveCount(5);
    await menu.getByRole("link", { name: "Settings" }).click();
    await expect(page).toHaveURL(/\/w\/acme\/settings$/);
    await expect(main(page).getByRole("link")).toHaveText(["Computes"]);
    await expect(part(page, "Organization")).toHaveCount(0);
  });

test("who has none of the pages reads not found", async ({ page }) => {
  await open(page, { ...ONE, ...pages("home", "sql"), ...person(false) });
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Not found");
  await expect(page).toHaveTitle("Not found · Krishiv Console");
  await expect(workspaceMenu(page).getByRole("link", { name: "Settings" })).toHaveCount(0);
});

test("the workspaces are listed only where there are several", async ({ page }) => {
  const overrides: Overrides = { ...ADMIN };
  const stubs = await open(page, overrides);
  await expect(part(page, "More settings").getByRole("link", { name: "Workspaces" })).toBeVisible();
  await expect(page.getByRole("banner").getByRole("button", { name: "acme. Change workspace" })).toBeVisible();
  Object.assign(overrides, ONE);
  await page.reload();
  await stubs.idle();
  await lists(page, ALL);
  await expect(part(page, "More settings").getByRole("link", { name: "Workspaces" })).toHaveCount(0);
});

test("a server that does not report what a person may do lists every page", async ({ page }) => {
  await open(page, { ...ONE, [`GET ${W}/me/capabilities`]: { status: 404, json: ERROR("not_found") } });
  await lists(page, ALL);
});

test("a report that cannot be read is an error with a retry", async ({ page }) => {
  const overrides: Overrides = {
    ...ONE,
    [`GET ${W}/me/capabilities`]: { status: 503, json: ERROR("unavailable") },
  };
  await open(page, overrides);
  const retry = main(page).getByRole("button", { name: /try again/i });
  await expect(retry).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText("Not found")).toHaveCount(0);
  Object.assign(overrides, ADMIN);
  await retry.click();
  await lists(page, ALL);
});

test("the organization's name is changed in place, on its version", async ({ page }) => {
  const overrides: Overrides = { ...ONE, ...ADMIN };
  overrides["PATCH /api/v1/org"] = { json: { ...ORGANIZATION, name: "Acme Group", version: ORGANIZATION.version + 1 } };
  const stubs = await open(page, overrides);
  const change = page.getByRole("button", { name: "Change the name" });
  await change.click();
  const dialog = page.getByRole("dialog", { name: "Change the name" });
  const name = dialog.getByRole("textbox");
  await expect(name).toHaveValue(ORGANIZATION.name);
  await name.fill("Acme Group");
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(row(page, "Name")).toContainText("Acme Group");
  const [sent] = stubs.sent.filter((s) => s.method === "PATCH");
  expect(sent?.request.postDataJSON()).toEqual({ name: "Acme Group" });
  expect(await sent?.request.headerValue("If-Match")).toBe(`"${ORGANIZATION.version}"`);
  await expect(change).toBeFocused();
});

test("a name somebody else changed is said, and a second Save replaces it", async ({ page }) => {
  const overrides: Overrides = { ...ONE, ...ADMIN };
  const stubs = await open(page, overrides);
  await page.getByRole("button", { name: "Change the name" }).click();
  const dialog = page.getByRole("dialog", { name: "Change the name" });
  await dialog.getByRole("textbox").fill("Acme Group");
  overrides["PATCH /api/v1/org"] = { status: 412, json: ERROR("conflict") };
  overrides["GET /api/v1/org"] = { json: { ...ORGANIZATION, name: "Acme Ltd", version: 9 } };
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(dialog).toContainText("Acme Ltd");
  await expect(dialog.getByRole("textbox")).toHaveValue("Acme Group");
  overrides["PATCH /api/v1/org"] = { json: { ...ORGANIZATION, name: "Acme Group", version: 10 } };
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(dialog).toHaveCount(0);
  const last = stubs.sent.filter((s) => s.method === "PATCH").at(-1);
  expect(await last?.request.headerValue("If-Match")).toBe('"9"');
});

test("the default compute is changed in place, on its version", async ({ page }) => {
  const stubs = await open(page, { ...ONE, ...ADMIN });
  const other = COMPUTES.items[0];
  await page.getByRole("button", { name: "Change the default compute" }).click();
  const dialog = page.getByRole("dialog", { name: "Default compute" });
  await dialog.getByRole("combobox").selectOption(other?.id ?? "");
  await fitsEverywhere(page, dialog, { modal: true });
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(row(page, "Default compute")).toContainText(other?.name ?? "");
  const [put] = stubs.sent.filter((s) => s.method === "PUT");
  expect(put?.path).toBe(`${W}/settings/compute.default`);
  expect(put?.request.postDataJSON()).toEqual({ value: other?.id });
});

test("the compute for agents is changed in place, and the other settings for agents go back as they were", async ({
  page,
}) => {
  const path = `${W}/settings/agents`;
  const overrides: Overrides = { ...ONE, ...ADMIN };
  const stubs = await open(page, overrides);
  const other = COMPUTES.items[0];
  await expect(row(page, "Compute for agents")).toContainText("None");
  await page.getByRole("button", { name: "Change the compute for agents" }).click();
  const dialog = page.getByRole("dialog", { name: "Compute for agents" });
  await dialog.getByRole("combobox").selectOption(other?.id ?? "");
  await fitsEverywhere(page, dialog, { modal: true });

  // Someone chose another one meanwhile: it is named, and nothing is written over it.
  const theirs = COMPUTES.items[1];
  overrides[`PUT ${path}`] = { status: 412, json: ERROR("precondition_failed") };
  overrides[`GET ${path}`] = { json: { ...AGENT_SETTINGS, default_mcp_compute: theirs?.id, version: 3 } };
  await dialog.getByRole("button", { name: "Save" }).click();
  // The name is in the list of choices too, so wait for the request itself.
  await expect.poll(() => stubs.sent.filter((s) => s.method === "PUT")).toHaveLength(1);
  await expect(dialog).toContainText(theirs?.name ?? "");

  delete overrides[`PUT ${path}`];
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(row(page, "Compute for agents")).toContainText(other?.name ?? "");
  const put = stubs.sent.filter((s) => s.method === "PUT").at(-1);
  expect(await put?.request.headerValue("If-Match")).toBe('"3"');
  // `toEqual` leaves out what is undefined: the version goes in the header only.
  expect(put?.request.postDataJSON()).toEqual({
    ...AGENT_SETTINGS,
    version: undefined,
    default_mcp_compute: other?.id,
  });
});

test("the search and its keys work on the settings of the workspace and of the organization", async ({ page }) => {
  const stubs = await open(page, { ...ONE, ...ADMIN });
  for (const path of ["/w/acme/settings", "/org/people"]) {
    await page.goto(path);
    await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
    await stubs.idle();
    await page.keyboard.press("?");
    await expect(page.getByRole("dialog", { name: "Keyboard shortcuts" })).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await page.keyboard.press("Control+k");
    await expect(page.getByRole("dialog").getByRole("combobox")).toBeFocused();
    await page.keyboard.press("Escape");
    await expect(page.getByRole("dialog")).toHaveCount(0);
  }
});

test("on a phone More lists the pages, and the overview last", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page, { ...ONE, ...ADMIN }, "/w/acme");
  await page.getByRole("button", { name: "More", exact: true }).click();
  // More stands in the place of the page.
  const settings = page.locator("section").filter({ has: page.getByRole("heading", { level: 2, name: "Settings" }) });
  await expect(settings.getByRole("link")).toHaveText([...PAGES, "Organization"]);
  await settings.getByRole("link", { name: "Organization" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/settings$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Settings");
});

test("the overview says how the system is", async ({ page }) => {
  const overrides: Overrides = { ...ONE, ...ADMIN };
  overrides["GET /api/v1/org/overview"] = { json: { ...OVERVIEW, system: { ...OVERVIEW.system, state: "failing" } } };
  await open(page, overrides);
  await expect(row(page, "System")).toContainText("Something does not work");
});

test("the feature flags are listed only while the server has one, and their page keeps its address", async ({
  page,
}) => {
  const overrides: Overrides = { "GET /api/v1/org/flags": { json: { items: [] } } };
  const stubs = await open(page, overrides);
  const entry = page.getByRole("main").getByRole("link", { name: /^Feature flags/ });
  await expect(page.getByRole("main").getByRole("link", { name: /^Quotas/ })).toBeVisible();
  expect(stubs.sent.filter((s) => s.path === "/api/v1/org/flags")).toHaveLength(1);
  await expect(entry).toHaveCount(0);
  await page.goto("/org/flags");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Feature flags");
  delete overrides["GET /api/v1/org/flags"];
  await page.goto("/w/acme/settings");
  await expect(entry).toHaveAttribute("href", "/org/flags");
});
