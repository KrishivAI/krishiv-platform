// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's workspaces: the list with state and date, no way to make or delete one; a workspace's page with
// its facts, the link into it and Rename (If-Match, a name taken or reserved, a 412); a change elsewhere read live; an
// unknown id; no access.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { NOW, stubApi, WORKSPACE, WORKSPACES, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const PAGE = `/org/workspaces/${WORKSPACE.id}`;
const API = `/api/v1/org/workspaces/${WORKSPACE.id}`;

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

const sentTo = (stubs: Awaited<ReturnType<typeof open>>, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);

async function openRename(page: Page) {
  await page.getByRole("button", { name: "More actions: acme" }).click();
  await page.getByRole("menuitem", { name: "Rename" }).click();
}

async function rename(page: Page, name: string) {
  await openRename(page);
  await page.getByRole("textbox", { name: "Name" }).fill(name);
  await page.getByRole("button", { name: "Save name" }).click();
}

test("the list shows each workspace's state and date, and opens its page", async ({ page }) => {
  await open(page, "/org/workspaces");
  const rows = page.getByRole("region", { name: "Workspaces" }).getByRole("row");
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(1).getByRole("cell")).toHaveText(["acme", "Active", "Nov 1, 2026"]);
  await expect(rows.nth(2).getByRole("cell")).toHaveText(["beta", "Active", "Nov 20, 2026"]);
  // This edition makes one workspace at set-up: nothing here offers another, or takes one away.
  await expect(page.getByRole("main").getByRole("button")).toHaveCount(0);
  await rows.nth(1).getByRole("link", { name: "acme" }).click();
  await expect(page).toHaveURL(new RegExp(`${PAGE}$`));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("acme");
});

test("a workspace's page has its facts and the link into it", async ({ page }) => {
  await open(page, PAGE);
  const details = page.getByRole("group", { name: "Details" });
  await expect(details.getByRole("definition")).toHaveText([
    "Active",
    "Asha Rao",
    "Nov 1, 2026",
    "acme-7f3k",
    WORKSPACE.id,
  ]);
  await expect(page.getByRole("link", { name: "Open workspace" })).toHaveAttribute("href", /\/w\/acme$/);
});

test("a workspace's page shows its members and its computes, with the way to all of them", async ({ page }) => {
  await open(page, PAGE);
  const members = page.getByRole("region", { name: "Members" });
  await expect(members.getByRole("listitem")).toHaveCount(6);
  await expect(members.getByRole("listitem").first()).toHaveText(/Asha Rao\s*Person/);
  await expect(members.getByRole("link", { name: "See all 6 members" })).toHaveAttribute("href", /\/w\/acme\/access$/);
  const computes = page.getByRole("region", { name: "Computes" });
  await expect(computes.getByRole("listitem").first()).toBeVisible();
  await expect(computes.getByRole("link", { name: "See all computes" })).toHaveAttribute(
    "href",
    /\/w\/acme\/computes$/,
  );
});

test("a part the reader may not see is left out", async ({ page }) => {
  await open(page, PAGE, {
    [`GET /api/v1/w/${WORKSPACE.id}/members`]: { status: 403, json: ERROR("forbidden") },
    [`GET /api/v1/w/${WORKSPACE.id}/role-bindings`]: { status: 403, json: ERROR("forbidden") },
  });
  await expect(page.getByRole("region", { name: "Computes" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Members" })).toHaveCount(0);
  await expect(page.getByText("Admins", { exact: true })).toHaveCount(0);
});

test("a workspace still being made offers neither Rename nor the link into it", async ({ page }) => {
  await open(page, PAGE, { [`GET ${API}`]: { json: { ...WORKSPACE, state: "creating" } } });
  await expect(page.getByText("Being created")).toBeVisible();
  await expect(page.getByRole("button", { name: /^More actions/ })).toHaveCount(0);
  await expect(page.getByRole("link", { name: "Open workspace" })).toHaveCount(0);
});

test("Rename sends the name with the version read", async ({ page }) => {
  const stubs = await open(page, PAGE);
  await rename(page, " acme-eu ");
  await expect(page.getByRole("status").filter({ hasText: "Renamed to" })).toHaveText("Renamed to acme-eu.");
  const patch = sentTo(stubs, "PATCH", API);
  expect(patch.map((p) => p.request.postDataJSON())).toEqual([{ name: "acme-eu" }]);
  expect(await patch[0]?.request.headerValue("If-Match")).toBe('"3"');
  await expect(page.getByRole("textbox", { name: "Name" })).toHaveCount(0);
});

test("a name that cannot be one is refused at the field, and nothing is sent", async ({ page }) => {
  const stubs = await open(page, PAGE);
  await rename(page, "2nd");
  const name = page.getByRole("textbox", { name: "Name" });
  await expect(name).toBeFocused();
  await expect(name).toHaveAccessibleDescription(/Use letters, digits, - and _, begin with a letter/);
  expect(sentTo(stubs, "PATCH", API)).toHaveLength(0);
});

test("the open Rename form, with a refused name, fits every screen", async ({ page }) => {
  test.slow();
  await open(page, PAGE);
  await rename(page, "2nd");
  await expect(page.getByRole("textbox", { name: "Name" })).toBeFocused();
  await fitsEverywhere(page, page.getByRole("dialog"), { modal: true });
});

test("a name taken is said in the page's words, a reserved one in the server's", async ({ page }) => {
  const key = `PATCH ${API}`;
  const overrides: Overrides = { [key]: { status: 409, json: ERROR("conflict") } };
  await open(page, PAGE, overrides);
  await rename(page, "beta");
  await expect(page.getByRole("alert")).toHaveText("Another workspace is called beta. Choose another name.");
  overrides[key] = { status: 400, json: { error: { code: "KRISHIV_NAME_RESERVED", message: "`admin` is reserved" } } };
  await page.getByRole("textbox", { name: "Name" }).fill("admin");
  await page.getByRole("button", { name: "Save name" }).click();
  await expect(page.getByRole("alert")).toHaveText("`admin` is reserved");
});

test("a rename made stale by someone else's change says so; the next save sends the version read again", async ({
  page,
}) => {
  const key = `PATCH ${API}`;
  const overrides: Overrides = { [key]: { status: 412, json: ERROR("precondition_failed") } };
  const stubs = await open(page, PAGE, overrides);
  // Renamed elsewhere: the page and the list, where the client finds a name's id, both answer the new name.
  const renamed = { ...WORKSPACE, name: "acme-us", version: 7 };
  overrides[`GET ${API}`] = { json: renamed };
  overrides["GET /api/v1/org/workspaces"] = {
    json: { ...WORKSPACES, items: WORKSPACES.items.map((w) => (w.id === renamed.id ? renamed : w)) },
  };
  await rename(page, "acme-eu");
  await expect(page.getByRole("alert")).toContainText("Someone else changed acme-us");
  await expect(page.getByRole("textbox", { name: "Name" })).toHaveValue("acme-eu");
  delete overrides[key];
  await page.getByRole("button", { name: "Save name" }).click();
  await expect(page.getByRole("status").filter({ hasText: "Renamed to" })).toHaveText("Renamed to acme-eu.");
  expect(await sentTo(stubs, "PATCH", API)[1]?.request.headerValue("If-Match")).toBe('"7"');
});

test("an unknown workspace says so and leads back to the list", async ({ page }) => {
  await open(page, PAGE, { [`GET ${API}`]: { status: 404, json: ERROR("not_found") } });
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("No such workspace");
  await page.getByRole("link", { name: "Back to workspaces" }).click();
  await expect(page).toHaveURL(/\/org\/workspaces$/);
});
