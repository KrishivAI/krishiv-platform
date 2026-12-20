// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Workspace settings: what is set, saving only what changed with `If-Match`, the default compute, a rename and its
// new address, the checks, a `412` and a partial refusal, and "not found" for anyone who is not a workspace admin.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { CAPABILITIES, COMPUTES, NOW, SETTINGS, stubApi, WORKSPACE, type Overrides } from "./stubs";

const SETTINGS_PATH = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/settings/";

async function open(page: Page, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto("/w/acme/settings");
  await stubs.settled();
  return stubs;
}
const sentTo = (stubs: Awaited<ReturnType<typeof open>>, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path.startsWith(path));
const field = (page: Page, name: string) => page.getByRole("textbox", { name });
const READ = "Ask before a statement reads more than (GB)";
const QUOTA = "Personal schema quota (GB)";
const ROWS = "Most rows in one download";
const save = (page: Page) => page.getByRole("button", { name: "Save changes" }).click();

test("the settings read as they are, and nothing is to save", async ({ page }) => {
  await open(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Settings");
  await expect(field(page, "Workspace name")).toHaveValue("acme");
  await expect(page.getByRole("combobox", { name: "Default compute" })).toHaveValue("cmp-1");
  await expect(field(page, READ)).toHaveValue("10");
  await expect(field(page, QUOTA)).toHaveValue("100");
  await expect(field(page, ROWS)).toHaveValue("500000");
  await expect(page.getByRole("button", { name: "Save changes" })).toBeDisabled();
});

test("an admin changes the default compute and a limit: only those are sent, each on its version", async ({ page }) => {
  const stubs = await open(page);
  const second = COMPUTES.items[1];
  await page.getByRole("combobox", { name: "Default compute" }).selectOption(second?.id ?? "");
  await field(page, QUOTA).fill("");
  await expect(page.getByText("Unsaved changes: 2")).toBeVisible();
  await save(page);
  await expect(page.getByRole("status").getByText("Saved.")).toBeVisible();
  const puts = sentTo(stubs, "PUT", SETTINGS_PATH);
  expect(puts.map((s) => [s.path.slice(SETTINGS_PATH.length), s.request.postDataJSON()])).toEqual([
    ["compute.default", { value: second?.id }],
    ["schema.personal_quota_bytes", { value: null }],
  ]);
  expect(await Promise.all(puts.map((s) => s.request.headerValue("If-Match")))).toEqual(['"2"', '"0"']);
  await expect(page.getByText(/Unsaved changes/)).toHaveCount(0);
  await expect(page.getByRole("status").filter({ hasText: "Saved." })).toBeFocused();
  await expect(page.getByRole("combobox", { name: "Default compute" })).toHaveValue(second?.id ?? "");
});

test("a rename goes last, on its version, and the address follows it", async ({ page }) => {
  const stubs = await open(page);
  await field(page, "Workspace name").fill("acme-prod");
  await field(page, ROWS).fill("1,000");
  await save(page);
  await expect(page).toHaveURL(/\/w\/acme-prod\/settings$/);
  const sent = stubs.sent.filter((s) => s.method === "PUT" || s.method === "PATCH");
  expect(sent.map((s) => [s.path, s.request.postDataJSON()])).toEqual([
    [`${SETTINGS_PATH}results.download_max_rows`, { value: 1000 }],
    ["/api/v1/org/workspaces/ws_01jde6x3rgf8xsrbaebxn7q37a", { name: "acme-prod" }],
  ]);
  expect(await sent[1]?.request.headerValue("If-Match")).toBe('"3"');
});

test("a value that cannot be read is said at its field, and nothing is sent", async ({ page }) => {
  const stubs = await open(page);
  await field(page, READ).fill("ten");
  await field(page, ROWS).fill("0");
  await save(page);
  await expect(page.getByText("Enter a number of GB, such as 10 or 0.5.")).toBeVisible();
  await expect(page.locator(".k-field-msg").getByText("Enter a whole number, at least 1.")).toBeVisible();
  await expect(field(page, READ)).toBeFocused();
  expect(sentTo(stubs, "PUT", SETTINGS_PATH)).toHaveLength(0);
  await page.getByRole("button", { name: "Discard" }).click();
  await expect(field(page, READ)).toHaveValue("10");
});

test("a setting someone else changed is named with their value, and a second Save replaces it", async ({ page }) => {
  const path = `${SETTINGS_PATH}statement.read_threshold_bytes`;
  const overrides: Overrides = {};
  const stubs = await open(page, overrides);
  await field(page, READ).fill("20");
  overrides[`PUT ${path}`] = { status: 412, json: ERROR("conflict") };
  overrides[`GET ${path}`] = {
    json: { ...SETTINGS["statement.read_threshold_bytes"], value: 5_000_000_000, version: 1 },
  };
  await save(page);
  await expect(page.getByText("Someone else changed this to 5 while you were here.")).toBeVisible();
  await expect(field(page, READ)).toHaveValue("20");
  delete overrides[`PUT ${path}`];
  await save(page);
  await expect(page.getByRole("status").getByText("Saved.")).toBeVisible();
  const puts = sentTo(stubs, "PUT", path);
  expect(await Promise.all(puts.map((s) => s.request.headerValue("If-Match")))).toEqual(['"0"', '"1"']);
});

test("a setting someone else set to what is typed here needs no second Save", async ({ page }) => {
  const path = `${SETTINGS_PATH}results.download_max_rows`;
  const overrides: Overrides = {};
  await open(page, overrides);
  await field(page, ROWS).fill("7000");
  overrides[`PUT ${path}`] = { status: 412, json: ERROR("conflict") };
  overrides[`GET ${path}`] = { json: { ...SETTINGS["results.download_max_rows"], value: 7000, version: 5 } };
  await save(page);
  await expect(page.getByRole("status").getByText("Saved.")).toBeVisible();
  await expect(page.getByRole("button", { name: "Save changes" })).toBeDisabled();
});

test("what saved stays saved when another change is refused", async ({ page }) => {
  await open(page, {
    [`PUT ${SETTINGS_PATH}results.download_max_rows`]: { status: 400, json: ERROR("too many rows") },
    "PATCH /api/v1/org/workspaces/ws_01jde6x3rgf8xsrbaebxn7q37a": { status: 409, json: ERROR("conflict") },
  });
  await field(page, "Workspace name").fill("beta");
  await field(page, READ).fill("20");
  await field(page, ROWS).fill("9000");
  await save(page);
  await expect(page.getByText("Another workspace is called beta.")).toBeVisible();
  await expect(field(page, "Workspace name")).toBeFocused();
  await expect(page.getByText("Unsaved changes: 2")).toBeVisible();
  await expect(field(page, READ)).toHaveValue("20");
  await expect(field(page, ROWS)).toHaveAttribute("aria-invalid", "true");
  await expect(page).toHaveURL(/\/w\/acme\/settings$/);
});

test("a default compute that is not in the list stays chosen", async ({ page }) => {
  await open(page, {
    [`GET ${SETTINGS_PATH}compute.default`]: { json: { ...SETTINGS["compute.default"], value: "cmp-gone" } },
  });
  await expect(
    page.getByRole("combobox", { name: "Default compute" }).getByRole("option", { selected: true }),
  ).toHaveText("cmp-gone (not in the list)");
});

test("anyone whose capability report has no settings entry reads not found, and nothing is asked", async ({ page }) => {
  const stubs = await open(page, {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
      json: { ...CAPABILITIES, pages: CAPABILITIES.pages.filter((e) => e !== "settings") },
    },
  });
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Not found");
  // The frame's compute picker reads `compute.default`, which every member may; the page itself asks for nothing.
  expect(sentTo(stubs, "GET", SETTINGS_PATH).map((s) => s.path)).toEqual([`${SETTINGS_PATH}compute.default`]);
  expect(stubs.sent.some((s) => s.path === `/api/v1/org/workspaces/${WORKSPACE.id}`)).toBe(false);
});

test("a capability report that cannot be read is an error with a retry, not a missing page", async ({ page }) => {
  const overrides: Overrides = {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { status: 503, json: ERROR("unavailable") },
  };
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page, overrides);
  await page.goto("/w/acme/settings");
  const retry = page.getByRole("main").getByRole("button", { name: /try again/i });
  await expect(retry).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText("Not found")).toHaveCount(0);
  delete overrides["GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities"];
  await retry.click();
  await expect(field(page, READ)).toHaveValue("10");
});

test("a computes list that cannot be read says so with a retry, and the set compute is not called gone", async ({
  page,
}) => {
  const overrides: Overrides = {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes": { status: 503, json: ERROR("unavailable") },
  };
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page, overrides);
  await page.goto("/w/acme/settings");
  const compute = page.getByRole("combobox", { name: "Default compute" });
  await expect(compute).toHaveValue("cmp-1");
  await expect(page.getByText("The list of computes did not load")).toBeVisible({ timeout: 15_000 });
  await expect(compute.getByRole("option", { name: /not in the list/ })).toHaveCount(0);
  await expect(field(page, READ)).toBeEnabled();
  delete overrides["GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes"];
  await page.getByRole("main").getByRole("button", { name: "Try again" }).click();
  await expect(compute.getByRole("option", { name: COMPUTES.items[0]?.name ?? "", exact: true })).toBeAttached();
  await expect(compute).toHaveValue("cmp-1");
  await expect(page.getByText("The list of computes did not load")).toHaveCount(0);
});
