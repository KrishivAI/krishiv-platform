// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Feature flags: the list with its search and states; a flag's default and description, Archive and Restore, the
// values set for the organization or a workspace, each on If-Match with a 412 said; a flag no longer declared can
// only be removed; no access for a member who is not an admin; and a workspace page works without its flags.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { NOT_LOADED, refuseNewChunks } from "./chunks";
import { NOW, stubApi, type Overrides } from "./stubs";
import { FLAGS } from "./stubs-flags";
import { fitsEverywhere } from "./widths";

const LIST = "/api/v1/org/flags";
const ORG = "org_01jde6x3rgf8xsrbaebxn7q33a";
const ACME = "ws_01jde6x3rgf8xsrbaebxn7q37a";
const EDITOR = FLAGS.find((f) => f.key === "new_editor")!;

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

type Stubs = Awaited<ReturnType<typeof open>>;
const sentTo = (stubs: Stubs, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);
const bodies = (stubs: Stubs, method: string, path: string) =>
  sentTo(stubs, method, path).map((s) => s.request.postDataJSON());
const versionOf = (stubs: Stubs, method: string, path: string) =>
  sentTo(stubs, method, path).at(-1)?.request.headerValue("If-Match");

/** An action in the menu of the flag, or of one place's row. */
async function choose(page: Page, name: string, action: string): Promise<void> {
  await page.getByRole("button", { name: `More actions: ${name}`, exact: true }).click();
  await page.getByRole("menuitem", { name: action, exact: true }).click();
}

test("the list shows each flag's state, default and in how many places it is set", async ({ page }) => {
  await open(page, "/org/flags");
  const rows = page.getByRole("region", { name: "Feature flags" }).getByRole("row");
  await expect(rows).toHaveCount(5);
  await expect(rows.nth(1).getByRole("cell")).toHaveText([
    "catalog_layout",
    "How the catalog lists its objects",
    "Active",
    "wide",
    "",
  ]);
  // Archived: the default Krishiv ships, not the one the organization had set.
  await expect(rows.nth(2).getByRole("cell").nth(2)).toHaveText("Archived");
  await expect(rows.nth(2).getByRole("cell").nth(3)).toHaveText("On");
  await expect(rows.nth(3).getByRole("cell").nth(4)).toHaveText("2 places");
  await expect(rows.nth(4).getByRole("cell").nth(2)).toHaveText("No longer used");
  await expect(rows.nth(3).getByRole("link")).toHaveAttribute("href", "/org/flags/new_editor");
});

test("the search reads names and descriptions, and a state keeps its own", async ({ page }) => {
  await open(page, "/org/flags");
  const links = page.getByRole("region", { name: "Feature flags" }).getByRole("link");
  const search = page.getByRole("searchbox", { name: "Find a flag" });
  await search.fill("STATISTICS");
  await expect(links).toHaveText(["fast_preview"]);
  await search.fill("");
  await page.getByRole("button", { name: "Active 2" }).click();
  await expect(links).toHaveText(["catalog_layout", "new_editor"]);
  await search.fill("nothing");
  await expect(page.getByText("No flag matches")).toBeVisible();
});

test("no flags is said; a member who is not an admin is told who manages them", async ({ page }) => {
  const overrides: Overrides = { [`GET ${LIST}`]: { json: { items: [] } } };
  await open(page, "/org/flags", overrides);
  await expect(page.getByText("No feature flags")).toBeVisible();
  overrides[`GET ${LIST}`] = { status: 403, json: ERROR("forbidden") };
  overrides[`GET ${LIST}/new_editor`] = { status: 403, json: ERROR("forbidden") };
  await page.reload();
  await expect(page.getByText("Only organization admins manage feature flags")).toBeVisible();
  await page.goto("/org/flags/new_editor");
  await expect(page.getByText("Only organization admins manage feature flags")).toBeVisible();
});

test("an unknown flag is said, with the way back", async ({ page }) => {
  await open(page, "/org/flags/gone", { [`GET ${LIST}/gone`]: { status: 404, json: ERROR("not_found") } });
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("No such feature flag");
  await expect(page.getByRole("link", { name: "All feature flags" })).toHaveAttribute("href", "/org/flags");
});

test("Edit sends only what changed, on If-Match; as shipped is null", async ({ page }) => {
  const stubs = await open(page, "/org/flags/catalog_layout");
  await page.getByRole("button", { name: "Edit", exact: true }).click();
  const value = page.getByRole("combobox", { name: "Default" });
  await expect(value).toBeFocused();
  await expect(value.getByRole("option")).toHaveText(["As shipped (compact)", "compact", "wide"]);
  // Nothing changed: the form closes and nothing is sent.
  await page.getByRole("button", { name: "Save" }).click();
  await expect(value).toHaveCount(0);
  expect(sentTo(stubs, "PATCH", `${LIST}/catalog_layout`)).toHaveLength(0);
  await page.getByRole("button", { name: "Edit", exact: true }).click();
  await value.selectOption("As shipped (compact)");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("status")).toHaveText("catalog_layout is saved.");
  expect(bodies(stubs, "PATCH", `${LIST}/catalog_layout`)).toEqual([{ default: null }]);
  expect(await versionOf(stubs, "PATCH", `${LIST}/catalog_layout`)).toBe('"2"');
});

test("a description over 500 characters is refused before it is sent", async ({ page }) => {
  const stubs = await open(page, "/org/flags/new_editor");
  await page.getByRole("button", { name: "Edit", exact: true }).click();
  await page.getByRole("textbox", { name: "Description" }).fill("a".repeat(501));
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText("Use at most 500 characters.")).toBeVisible();
  expect(sentTo(stubs, "PATCH", `${LIST}/new_editor`)).toHaveLength(0);
});

test("Archive asks first and says the default that applies; Restore does not ask", async ({ page }) => {
  const stubs = await open(page, "/org/flags/new_editor");
  await choose(page, "new_editor", "Archive");
  const dialog = page.getByRole("dialog", { name: "Archive new_editor?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("the default Krishiv ships: Off");
  await dialog.getByRole("button", { name: "Archive" }).click();
  await expect(page.getByRole("status")).toHaveText("new_editor is archived.");
  expect(bodies(stubs, "PATCH", `${LIST}/new_editor`)).toEqual([{ state: "archived" }]);
  await page.goto("/org/flags/fast_preview");
  await expect(page.getByText("Archived: every workspace has the default Krishiv ships, On.")).toBeVisible();
  await choose(page, "fast_preview", "Restore");
  await expect(page.getByRole("status")).toHaveText("fast_preview is active again.");
  expect(bodies(stubs, "PATCH", `${LIST}/fast_preview`)).toEqual([{ state: "active" }]);
});

test("the values name their place and end; one is changed with its end kept, and removed after asking", async ({
  page,
}) => {
  const stubs = await open(page, "/org/flags/new_editor");
  const rows = page.getByRole("region", { name: "Where new_editor is set" }).getByRole("row");
  await expect(rows.nth(1).getByRole("cell").nth(0)).toHaveText("Whole organization");
  await expect(rows.nth(1).getByRole("cell").nth(2)).toContainText("Ended");
  await expect(rows.nth(2).getByRole("cell").nth(0)).toHaveText("acme");
  await expect(rows.nth(2).getByRole("cell").nth(1)).toHaveText("On");
  await choose(page, "acme", "Change");
  const value = page.getByRole("combobox", { name: "Value" });
  await expect(value).toBeFocused();
  await value.selectOption("Off");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("status")).toHaveText("new_editor is Off for acme.");
  const rule = `${LIST}/new_editor/rules/workspace/${ACME}`;
  expect(bodies(stubs, "PUT", rule)).toEqual([{ value: false, expires_at: "2027-01-15T08:00:00Z" }]);
  expect(await versionOf(stubs, "PUT", rule)).toBe('"7"');
  await choose(page, "Whole organization", "Remove");
  await fitsEverywhere(page, page.getByRole("dialog"), { modal: true });
  await page.getByRole("dialog").getByRole("button", { name: "Remove" }).click();
  await expect(page.getByRole("status")).toHaveText("The value for Whole organization is removed.");
  expect(sentTo(stubs, "DELETE", `${LIST}/new_editor/rules/org/${ORG}`)).toHaveLength(1);
});

test("Set a value offers only the places without one, and sends no end when none is given", async ({ page }) => {
  const stubs = await open(page, "/org/flags/catalog_layout", {
    [`GET ${LIST}/catalog_layout`]: {
      json: { ...FLAGS[0], rules: [{ scope: "workspace", scope_id: ACME, value: "compact", expires_at: null }] },
    },
  });
  await page.getByRole("button", { name: "Set a value" }).click();
  const place = page.getByRole("combobox", { name: "Where" });
  await expect(place).toBeFocused();
  await expect(place.getByRole("option").first()).toHaveText("Whole organization");
  await expect(place.getByRole("option", { name: "acme", exact: true })).toHaveCount(0);
  await page.getByRole("combobox", { name: "Value" }).selectOption("wide");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("status")).toHaveText("catalog_layout is wide for Whole organization.");
  expect(bodies(stubs, "PUT", `${LIST}/catalog_layout/rules/org/${ORG}`)).toEqual([
    { value: "wide", expires_at: null },
  ]);
});

test("a change someone else made first is said, what was typed stays, and the next save is on the new version", async ({
  page,
}) => {
  const overrides: Overrides = {};
  const stubs = await open(page, "/org/flags/new_editor", overrides);
  await page.getByRole("button", { name: "Edit", exact: true }).click();
  const text = page.getByRole("textbox", { name: "Description" });
  await text.fill("Mine");
  overrides[`PATCH ${LIST}/new_editor`] = { status: 412, json: ERROR("version_conflict") };
  overrides[`GET ${LIST}/new_editor`] = { json: { ...EDITOR, version: 8, default: true } };
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toContainText("Someone else changed new_editor in the meantime.");
  await expect(text).toHaveValue("Mine");
  delete overrides[`PATCH ${LIST}/new_editor`];
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("status")).toHaveText("new_editor is saved.");
  expect(await versionOf(stubs, "PATCH", `${LIST}/new_editor`)).toBe('"8"');
  // The default was left alone: the one set meanwhile is not written back.
  expect(bodies(stubs, "PATCH", `${LIST}/new_editor`).at(-1)).toEqual({ description: "Mine" });
});

test("a value's form follows what someone else changed, except what was typed", async ({ page }) => {
  const overrides: Overrides = {};
  const stubs = await open(page, "/org/flags/new_editor", overrides);
  const rule = `${LIST}/new_editor/rules/workspace/${ACME}`;
  await choose(page, "acme", "Change");
  await page.getByRole("combobox", { name: "Value" }).selectOption("Off");
  overrides[`PUT ${rule}`] = { status: 412, json: ERROR("version_conflict") };
  const theirs = { scope: "workspace", scope_id: ACME, value: true, expires_at: "2027-02-20T08:00:00Z" };
  overrides[`GET ${LIST}/new_editor`] = { json: { ...EDITOR, version: 8, rules: [theirs] } };
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toContainText("Someone else changed new_editor in the meantime.");
  delete overrides[`PUT ${rule}`];
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("status")).toHaveText("new_editor is Off for acme.");
  expect(bodies(stubs, "PUT", rule).at(-1)).toEqual({ value: false, expires_at: "2027-02-20T08:00:00Z" });
  expect(await versionOf(stubs, "PUT", rule)).toBe('"8"');
});

test("a place that got a value while the form was open is changed on the next save", async ({ page }) => {
  const overrides: Overrides = { [`GET ${LIST}/new_editor`]: { json: { ...EDITOR, rules: [] } } };
  const stubs = await open(page, "/org/flags/new_editor", overrides);
  const rule = `${LIST}/new_editor/rules/org/${ORG}`;
  await page.getByRole("button", { name: "Set a value" }).click();
  overrides[`PUT ${rule}`] = { status: 412, json: ERROR("version_conflict") };
  const theirs = { scope: "org", scope_id: ORG, value: false, expires_at: null };
  overrides[`GET ${LIST}/new_editor`] = { json: { ...EDITOR, version: 8, rules: [theirs] } };
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toContainText("Someone else changed new_editor in the meantime.");
  await expect(page.getByRole("combobox", { name: "Where" })).toHaveCount(0);
  delete overrides[`PUT ${rule}`];
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("status")).toHaveText("new_editor is On for Whole organization.");
  expect(bodies(stubs, "PUT", rule).at(-1)).toEqual({ value: true, expires_at: null });
  expect(await versionOf(stubs, "PUT", rule)).toBe('"8"');
});

test("a value removed while its form was open is set anew on the next save", async ({ page }) => {
  const overrides: Overrides = {};
  const stubs = await open(page, "/org/flags/new_editor", overrides);
  const rule = `${LIST}/new_editor/rules/workspace/${ACME}`;
  await choose(page, "acme", "Change");
  await page.getByRole("combobox", { name: "Value" }).selectOption("Off");
  overrides[`PUT ${rule}`] = { status: 412, json: ERROR("version_conflict") };
  const rules = EDITOR.rules.filter((r) => r.scope_id !== ACME);
  overrides[`GET ${LIST}/new_editor`] = { json: { ...EDITOR, version: 8, rules } };
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toContainText("Someone else changed new_editor in the meantime.");
  await expect(page.getByRole("heading", { name: "Set a value" })).toBeVisible();
  await expect(page.getByRole("combobox", { name: "Where" })).toHaveValue(ACME);
  await expect(page.getByRole("combobox", { name: "Value" })).toHaveValue("false");
  delete overrides[`PUT ${rule}`];
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("status")).toHaveText("new_editor is Off for acme.");
  expect(bodies(stubs, "PUT", rule).at(-1)).toEqual({ value: false, expires_at: null });
  expect(await versionOf(stubs, "PUT", rule)).toBe('"8"');
});

test("a value removed with its workspace closes its form", async ({ page }) => {
  const gone = { scope: "workspace", scope_id: "ws_gone", value: true, expires_at: null };
  const overrides: Overrides = { [`GET ${LIST}/new_editor`]: { json: { ...EDITOR, rules: [gone] } } };
  await open(page, "/org/flags/new_editor", overrides);
  await choose(page, "ws_gone", "Change");
  overrides[`PUT ${LIST}/new_editor/rules/workspace/ws_gone`] = { status: 412, json: ERROR("version_conflict") };
  overrides[`GET ${LIST}/new_editor`] = { json: { ...EDITOR, version: 8, rules: [] } };
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toContainText("Someone else changed new_editor in the meantime.");
  await expect(page.getByRole("button", { name: "Save" })).toHaveCount(0);
});

test("a removal is on the flag as it was when it was asked, not as read again since", async ({ page }) => {
  const overrides: Overrides = {};
  const stubs = await open(page, "/org/flags/new_editor", overrides);
  await choose(page, "acme", "Remove");
  const dialog = page.getByRole("dialog");
  await expect(dialog).toBeVisible();
  const [org, acme] = EDITOR.rules;
  overrides[`GET ${LIST}/new_editor`] = {
    json: { ...EDITOR, version: 8, description: "Theirs", rules: [org, { ...acme, value: false }] },
  };
  // The tab comes back to the front a minute later: the flag is read again under the open question.
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await expect(page.getByText("Theirs")).toBeAttached();
  await dialog.getByRole("button", { name: "Remove" }).click();
  await expect.poll(() => sentTo(stubs, "DELETE", `${LIST}/new_editor/rules/workspace/${ACME}`).length).toBe(1);
  expect(await versionOf(stubs, "DELETE", `${LIST}/new_editor/rules/workspace/${ACME}`)).toBe('"7"');
});

test("a flag no longer declared can only be removed", async ({ page }) => {
  const stubs = await open(page, "/org/flags/old_menu");
  await expect(page.getByText("no longer uses the flag")).toBeVisible();
  for (const name of ["Edit", "Set a value"]) await expect(page.getByRole("button", { name })).toHaveCount(0);
  await page.getByRole("button", { name: "More actions: old_menu" }).click();
  await expect(page.getByRole("menuitem")).toHaveText(["History", "Remove flag"]);
  await page.keyboard.press("Escape");
  await choose(page, "old_menu", "Remove flag");
  await page.getByRole("dialog", { name: "Remove old_menu?" }).getByRole("button", { name: "Remove flag" }).click();
  await expect(page).toHaveURL("/org/flags");
  expect(sentTo(stubs, "DELETE", `${LIST}/old_menu`)).toHaveLength(1);
  expect(await versionOf(stubs, "DELETE", `${LIST}/old_menu`)).toBe('"3"');
});

test("a workspace page reads its flags once, and works when they cannot be read", async ({ page }) => {
  const path = `/api/v1/w/${ACME}/flags`;
  const stubs = await open(page, "/w/acme/computes", { [`GET ${path}`]: { status: 500, json: ERROR("internal") } });
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Computes");
  expect(sentTo(stubs, "GET", path)).toHaveLength(1);
});

test("a question whose code does not load says so, changes nothing, and offers a reload", async ({ page }) => {
  const chunks = await refuseNewChunks(page);
  const stubs = await open(page, "/org/flags/new_editor");
  // The area's menu is a part of its own: it is there before the rest is refused.
  await expect(page.getByRole("complementary", { name: "Settings" }).getByRole("link").first()).toBeVisible();
  chunks.failing = true;
  // The message is at the end of the page, below a window this low.
  await page.setViewportSize({ width: 1280, height: 400 });
  await choose(page, "new_editor", "Archive");
  await expect(page.getByRole("heading", NOT_LOADED)).toBeInViewport({ ratio: 1 });
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("new_editor");
  expect(chunks.refused).toBeGreaterThan(0);
  expect(sentTo(stubs, "PATCH", `${LIST}/new_editor`)).toHaveLength(0);
  chunks.failing = false;
  await page.getByRole("button", { name: "Reload" }).click();
  await expect(page.getByRole("heading", NOT_LOADED)).toHaveCount(0);
  await choose(page, "new_editor", "Archive");
  await expect(page.getByRole("dialog", { name: "Archive new_editor?" })).toBeVisible();
});
