// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's settings: its name saved with If-Match, Discard, a name refused at the field, a 412 that says what
// someone else set, a save that fails. Product analytics, a form of its own: each setting its own PUT, a 412
// that brings the same number, and a read begun before a save that must not undo it.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { NOW, ORGANIZATION, stubApi, type Overrides } from "./stubs";

const API = "/api/v1/org";

async function open(page: Page, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto("/org/settings");
  await stubs.settled();
  return stubs;
}

const patches = (stubs: Awaited<ReturnType<typeof open>>) =>
  stubs.sent.filter((s) => s.method === "PATCH" && s.path === API);
const field = (page: Page) => page.getByRole("textbox", { name: "Organization name" });
const save = (page: Page) => page.getByRole("button", { name: "Save changes" });

test("the name is saved with the version read, and the result takes the focus", async ({ page }) => {
  const stubs = await open(page);
  await expect(field(page)).toHaveValue("Acme Data");
  await expect(save(page)).toBeDisabled();
  await field(page).fill(" Acme Group ");
  await expect(page.getByText("Unsaved changes")).toBeVisible();
  await save(page).click();
  const status = page.getByRole("status").filter({ hasText: "Saved." });
  await expect(status).toBeFocused();
  await expect(field(page)).toHaveValue("Acme Group");
  await expect(save(page)).toBeDisabled();
  expect(patches(stubs).map((p) => p.request.postDataJSON())).toEqual([{ name: "Acme Group" }]);
  expect(await patches(stubs)[0]?.request.headerValue("If-Match")).toBe(`"${ORGANIZATION.version}"`);
});

test("Discard brings back the name served", async ({ page }) => {
  const stubs = await open(page);
  await field(page).fill("Other");
  await page.getByRole("form", { name: "Organization settings" }).getByRole("button", { name: "Discard" }).click();
  await expect(field(page)).toHaveValue("Acme Data");
  expect(patches(stubs)).toHaveLength(0);
});

test("an empty or too long name is refused at the field, and nothing is sent", async ({ page }) => {
  const stubs = await open(page);
  await field(page).fill("  ");
  await save(page).click();
  await expect(field(page)).toBeFocused();
  await expect(field(page)).toHaveAccessibleDescription(/^Enter a name\./);
  await field(page).fill("a".repeat(101));
  await save(page).click();
  await expect(field(page)).toHaveAccessibleDescription(/^Use at most 100 characters\./);
  expect(patches(stubs)).toHaveLength(0);
});

test("a save over someone else's change says what they set; the next one replaces it", async ({ page }) => {
  const key = `PATCH ${API}`;
  const overrides: Overrides = { [key]: { status: 412, json: ERROR("precondition_failed") } };
  const stubs = await open(page, overrides);
  overrides[`GET ${API}`] = { json: { ...ORGANIZATION, name: "Acme Holdings", version: 5 } };
  await field(page).fill("Acme Group");
  await save(page).click();
  await expect(field(page)).toHaveAccessibleDescription(/^Someone else changed this to Acme Holdings/);
  await expect(field(page)).toHaveValue("Acme Group");
  delete overrides[key];
  await save(page).click();
  await expect(page.getByRole("status").filter({ hasText: "Saved." })).toBeFocused();
  expect(await patches(stubs)[1]?.request.headerValue("If-Match")).toBe('"5"');
});

test("a save that fails keeps what was typed and says why", async ({ page }) => {
  await open(page, { [`PATCH ${API}`]: { status: 500, json: ERROR("internal") } });
  await field(page).fill("Acme Group");
  await save(page).click();
  await expect(page.getByRole("alert")).toHaveText("The settings were not saved. refused");
  await expect(field(page)).toHaveValue("Acme Group");
  await expect(save(page)).toBeEnabled();
});

const EVENTS = "/api/v1/org/settings/analytics.events";
const DAYS = "/api/v1/org/settings/analytics.retention_days";
const analytics = (page: Page) => page.getByRole("form", { name: "Product analytics settings" });
const days = (page: Page) => analytics(page).getByRole("textbox", { name: "Keep events for (days)" });
const choice = (page: Page, name: "On" | "Off") => analytics(page).getByRole("radio", { name, exact: true });
const saveAnalytics = (page: Page) => analytics(page).getByRole("button", { name: "Save analytics settings" });
const puts = (stubs: Awaited<ReturnType<typeof open>>) => stubs.sent.filter((s) => s.method === "PUT");

test("product analytics are off until an admin turns them on; only what changed is sent", async ({ page }) => {
  const stubs = await open(page);
  await expect(choice(page, "Off")).toBeChecked();
  await expect(analytics(page)).toContainText("The open-source edition sends nothing anywhere.");
  await expect(saveAnalytics(page)).toBeDisabled();
  await choice(page, "On").check();
  await saveAnalytics(page).click();
  await expect(analytics(page).getByRole("status").filter({ hasText: "Saved." })).toBeFocused();
  await expect(choice(page, "On")).toBeChecked();
  await expect(saveAnalytics(page)).toBeDisabled();
  expect(puts(stubs).map((p) => [p.path, p.request.postDataJSON()])).toEqual([[EVENTS, { value: "on" }]]);
  expect(await puts(stubs)[0]?.request.headerValue("If-Match")).toBe('"0"');
});

test("the days events are kept are a whole number from 7 to 395", async ({ page }) => {
  const stubs = await open(page);
  await days(page).fill("396");
  await saveAnalytics(page).click();
  await expect(days(page)).toBeFocused();
  await expect(days(page)).toHaveAccessibleDescription(/^Enter a whole number from 7 to 395\./);
  expect(puts(stubs)).toHaveLength(0);
  await days(page).fill("30");
  await saveAnalytics(page).click();
  await expect(analytics(page).getByRole("status").filter({ hasText: "Saved." })).toBeFocused();
  expect(puts(stubs).map((p) => [p.path, p.request.postDataJSON()])).toEqual([[DAYS, { value: 30 }]]);
  expect(await puts(stubs)[0]?.request.headerValue("If-Match")).toBe('"2"');
});

test("days another admin set meanwhile are named; what saved beside them stays saved", async ({ page }) => {
  const key = `PUT ${DAYS}`;
  const overrides: Overrides = { [key]: { status: 412, json: ERROR("precondition_failed") } };
  const stubs = await open(page, overrides);
  await expect(days(page)).toHaveValue("90"); // read before the other admin's change
  const setting = (key: string, value: unknown, version: number) => ({ json: { key, value, version, set_at: NOW } });
  overrides[`GET ${DAYS}`] = setting("analytics.retention_days", 60, 3);
  overrides[`GET ${EVENTS}`] = setting("analytics.events", "on", 1);
  await choice(page, "On").check();
  await days(page).fill("30");
  await saveAnalytics(page).click();
  await expect(days(page)).toBeFocused();
  await expect(days(page)).toHaveAccessibleDescription(/^Someone else changed this to 60/);
  await expect(days(page)).toHaveValue("30");
  await expect(choice(page, "On")).toBeChecked();
  delete overrides[key];
  await saveAnalytics(page).click();
  await expect(analytics(page).getByRole("status").filter({ hasText: "Saved." })).toBeFocused();
  expect(puts(stubs).map((p) => p.path)).toEqual([EVENTS, DAYS, DAYS]);
  expect(await puts(stubs)[2]?.request.headerValue("If-Match")).toBe('"3"');
});

test("Discard in product analytics leaves the name being typed", async ({ page }) => {
  await open(page);
  await field(page).fill("Acme Group");
  await choice(page, "On").check();
  await analytics(page).getByRole("button", { name: "Discard" }).click();
  await expect(choice(page, "Off")).toBeChecked();
  await expect(field(page)).toHaveValue("Acme Group");
});

test("the same number set by another admin, typed differently, is no conflict", async ({ page }) => {
  const overrides: Overrides = { [`PUT ${DAYS}`]: { status: 412, json: ERROR("precondition_failed") } };
  const stubs = await open(page, overrides);
  await expect(days(page)).toHaveValue("90"); // read before the other admin's change
  overrides[`GET ${DAYS}`] = { json: { key: "analytics.retention_days", value: 30, version: 3, set_at: NOW } };
  await days(page).fill(" 030 ");
  await saveAnalytics(page).click();
  await expect(analytics(page).getByRole("status").filter({ hasText: "Saved." })).toBeFocused();
  await expect(days(page)).toHaveValue("30");
  await expect(saveAnalytics(page)).toBeDisabled();
  expect(puts(stubs)).toHaveLength(1);
});

test("a read begun before a save does not bring the old value back", async ({ page }) => {
  await page.clock.install({ time: new Date(NOW) });
  const stubs = await stubApi(page);
  await page.goto("/org/settings");
  await stubs.settled();
  await choice(page, "On").check();
  let release = () => {};
  const held = new Promise<void>((done) => (release = done));
  let answered = () => {};
  const late = new Promise<void>((done) => (answered = done));
  let reads = 0;
  await page.route(`**${EVENTS}`, async (route) => {
    if (route.request().method() !== "GET") return route.fallback();
    reads++;
    await held;
    // The page may have given this read up by now.
    await route
      .fulfill({ json: { key: "analytics.events", value: "off", version: 0, set_at: null } })
      .catch(() => undefined);
    answered();
  });
  await page.clock.runFor(31_000);
  await expect.poll(() => reads).toBeGreaterThanOrEqual(1);
  await saveAnalytics(page).click();
  await expect(analytics(page).getByRole("status").filter({ hasText: "Saved." })).toBeFocused();
  release();
  await late;
  await page.clock.runFor(1_000);
  await expect(choice(page, "On")).toBeChecked();
  await expect(choice(page, "Off")).not.toBeChecked();
});

test("product analytics that cannot be read say so, and the name can still be changed", async ({ page }) => {
  await open(page, { [`GET ${EVENTS}`]: { status: 403, json: ERROR("forbidden") } });
  await expect(page.getByRole("button", { name: /try again|retry/i })).toBeVisible();
  await expect(field(page)).toBeEnabled();
});
