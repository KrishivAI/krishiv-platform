// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's settings: its name saved with If-Match, Discard, a name refused at the field, a 412 that says what
// someone else set, a save that fails. Product analytics, in the same form: each setting its own PUT, a 412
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
const discard = (page: Page) => page.getByRole("button", { name: "Discard" });

test("the name is saved with the version read, and the result takes the focus", async ({ page }) => {
  const stubs = await open(page);
  await expect(field(page)).toHaveValue("Acme Data");
  await expect(save(page)).toHaveCount(0); // the save bar is there only for a change
  await field(page).fill(" Acme Group ");
  await expect(page.getByText("Unsaved changes: 1")).toBeVisible();
  await save(page).click();
  const status = page.getByRole("status").filter({ hasText: "Saved." });
  await expect(status).toBeFocused();
  await expect(field(page)).toHaveValue("Acme Group");
  await expect(save(page)).toHaveCount(0);
  expect(patches(stubs).map((p) => p.request.postDataJSON())).toEqual([{ name: "Acme Group" }]);
  expect(await patches(stubs)[0]?.request.headerValue("If-Match")).toBe(`"${ORGANIZATION.version}"`);
});

test("Discard brings back the name served", async ({ page }) => {
  const stubs = await open(page);
  await field(page).fill("Other");
  await discard(page).click();
  await expect(field(page)).toHaveValue("Acme Data");
  await expect(field(page)).toBeFocused();
  await expect(discard(page)).toHaveCount(0);
  expect(patches(stubs)).toHaveLength(0);
});

test("an empty or too long name is refused at the field, and nothing is sent", async ({ page }) => {
  const stubs = await open(page);
  await field(page).fill("  ");
  await save(page).click();
  await expect(field(page)).toBeFocused();
  await expect(field(page)).toHaveAccessibleDescription(/Enter a name\./);
  await field(page).fill("a".repeat(101));
  await save(page).click();
  await expect(field(page)).toHaveAccessibleDescription(/Use at most 100 characters\./);
  expect(patches(stubs)).toHaveLength(0);
});

test("a save over someone else's change says what they set; the next one replaces it", async ({ page }) => {
  const key = `PATCH ${API}`;
  const overrides: Overrides = { [key]: { status: 412, json: ERROR("precondition_failed") } };
  const stubs = await open(page, overrides);
  overrides[`GET ${API}`] = { json: { ...ORGANIZATION, name: "Acme Holdings", version: 5 } };
  await field(page).fill("Acme Group");
  await save(page).click();
  await expect(field(page)).toHaveAccessibleDescription(/Someone else changed this to Acme Holdings/);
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
const analytics = (page: Page) => page.getByRole("region", { name: "Product analytics" });
const days = (page: Page) => analytics(page).getByRole("textbox", { name: "Keep events for (days)" });
const events = (page: Page) => analytics(page).getByRole("switch", { name: "Record events" });
const puts = (stubs: Awaited<ReturnType<typeof open>>) => stubs.sent.filter((s) => s.method === "PUT");

test("product analytics are off until an admin turns them on; only what changed is sent", async ({ page }) => {
  const stubs = await open(page);
  await expect(events(page)).not.toBeChecked();
  await expect(analytics(page)).toContainText(
    "Records calls and flag changes. The open-source edition keeps them in this installation's storage.",
  );
  await expect(save(page)).toHaveCount(0);
  await events(page).check();
  await save(page).click();
  await expect(page.getByRole("status").filter({ hasText: "Saved." })).toBeFocused();
  await expect(events(page)).toBeChecked();
  await expect(save(page)).toHaveCount(0);
  expect(puts(stubs).map((p) => [p.path, p.request.postDataJSON()])).toEqual([[EVENTS, { value: "on" }]]);
  expect(await puts(stubs)[0]?.request.headerValue("If-Match")).toBe('"0"');
});

test("the days events are kept are a whole number from 7 to 395", async ({ page }) => {
  const stubs = await open(page);
  await days(page).fill("396");
  await save(page).click();
  await expect(days(page)).toBeFocused();
  await expect(days(page)).toHaveAccessibleDescription(/Enter a whole number from 7 to 395\./);
  expect(puts(stubs)).toHaveLength(0);
  await days(page).fill("30");
  await save(page).click();
  await expect(page.getByRole("status").filter({ hasText: "Saved." })).toBeFocused();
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
  await events(page).check();
  await days(page).fill("30");
  await save(page).click();
  await expect(days(page)).toBeFocused();
  await expect(days(page)).toHaveAccessibleDescription(/Someone else changed this to 60/);
  await expect(days(page)).toHaveValue("30");
  await expect(events(page)).toBeChecked();
  delete overrides[key];
  await save(page).click();
  await expect(page.getByRole("status").filter({ hasText: "Saved." })).toBeFocused();
  expect(puts(stubs).map((p) => p.path)).toEqual([EVENTS, DAYS, DAYS]);
  expect(await puts(stubs)[2]?.request.headerValue("If-Match")).toBe('"3"');
});

test("one Save saves the name and analytics; Discard gives both back", async ({ page }) => {
  const stubs = await open(page);
  await events(page).check();
  await discard(page).click();
  await expect(events(page)).not.toBeChecked();
  await expect(events(page)).toBeFocused();
  await field(page).fill("Acme Group");
  await events(page).check();
  await expect(page.getByText("Unsaved changes: 2")).toBeVisible();
  await discard(page).click();
  await expect(field(page)).toHaveValue("Acme Data");
  await expect(events(page)).not.toBeChecked();
  await field(page).fill("Acme Group");
  await events(page).check();
  await save(page).click();
  await expect(page.getByRole("status").filter({ hasText: "Saved." })).toBeFocused();
  expect(patches(stubs)).toHaveLength(1);
  expect(puts(stubs).map((p) => p.path)).toEqual([EVENTS]);
});

test("a name that is refused does not hold back analytics, and only the name is left to save", async ({ page }) => {
  const stubs = await open(page, { [`PATCH ${API}`]: { status: 500, json: ERROR("internal") } });
  await field(page).fill("Acme Group");
  await events(page).check();
  await save(page).click();
  await expect(page.getByRole("alert")).toHaveText("The settings were not saved. refused");
  await expect(page.getByText("Unsaved changes: 1")).toBeVisible();
  await expect(field(page)).toHaveValue("Acme Group");
  await expect(events(page)).toBeChecked();
  expect(puts(stubs).map((p) => p.path)).toEqual([EVENTS]);
});

test("the same number set by another admin, typed differently, is no conflict", async ({ page }) => {
  const overrides: Overrides = { [`PUT ${DAYS}`]: { status: 412, json: ERROR("precondition_failed") } };
  const stubs = await open(page, overrides);
  await expect(days(page)).toHaveValue("90"); // read before the other admin's change
  overrides[`GET ${DAYS}`] = { json: { key: "analytics.retention_days", value: 30, version: 3, set_at: NOW } };
  await days(page).fill(" 030 ");
  await save(page).click();
  await expect(page.getByRole("status").filter({ hasText: "Saved." })).toBeFocused();
  await expect(days(page)).toHaveValue("30");
  await expect(save(page)).toHaveCount(0);
  expect(puts(stubs)).toHaveLength(1);
});

test("a read begun before a save does not bring the old value back", async ({ page }) => {
  await page.clock.install({ time: new Date(NOW) });
  const stubs = await stubApi(page);
  await page.goto("/org/settings");
  await stubs.settled();
  await events(page).check();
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
  await save(page).click();
  await expect(page.getByRole("status").filter({ hasText: "Saved." })).toBeFocused();
  release();
  await late;
  await page.clock.runFor(1_000);
  await expect(events(page)).toBeChecked();
});

test("product analytics that cannot be read say so, and the name can still be changed", async ({ page }) => {
  await open(page, { [`GET ${EVENTS}`]: { status: 403, json: ERROR("forbidden") } });
  await expect(page.getByRole("button", { name: /try again|retry/i })).toBeVisible();
  await expect(field(page)).toBeEnabled();
});
