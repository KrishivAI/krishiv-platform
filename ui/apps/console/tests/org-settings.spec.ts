// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's settings: its name saved with If-Match, Discard, a name refused at the field, a 412 that says what
// someone else set, a save that fails.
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
  await page.getByRole("button", { name: "Discard" }).click();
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
