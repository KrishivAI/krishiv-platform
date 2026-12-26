// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Compute policies (`/w/{ws}/settings/compute-policies`): the list and what each allows; New, Edit and Delete with what
// each sends; the preview; a 409, a 412 and a lost answer said in the page's words; the computes outside their policy.
import { expect, test, type Page } from "@playwright/test";
import { COMPUTE_POLICIES_SERVED } from "../src/lib/compute-policies/served";
import { ERROR } from "./auth-helpers";
import { COMPUTE_POLICIES, NIGHTLY, NOW, stubApi, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const POLICIES = `${W}/compute-policies`;
const [TEAM] = COMPUTE_POLICIES.items;

async function open(page: Page, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto("/w/acme/settings/compute-policies");
  await stubs.settled();
  return stubs;
}
const sentTo = (stubs: Awaited<ReturnType<typeof open>>, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);
const row = (page: Page, name: string) =>
  page.getByRole("region", { name: "Compute policies" }).getByRole("row", { name });
async function press(page: Page, action: string, name: string) {
  await page.getByRole("button", { name: `More actions: ${name}`, exact: true }).click();
  await page.getByRole("menuitem", { name: action, exact: true }).click();
}
const newForm = (page: Page) => page.getByRole("dialog", { name: "New policy" });

// The page's own tests run once its routes are served; until then its address is not found
// (`compute-policies-unserved.spec.ts`).
test.skip(!COMPUTE_POLICIES_SERVED, "the compute policy routes are not served yet");

async function choose(page: Page, q: string, name: string) {
  await page.getByRole("button", { name: "New policy" }).click();
  await newForm(page).getByRole("searchbox").fill(q);
  await newForm(page).getByRole("radio", { name }).check();
}

test("the list says whose each policy is and what it allows", async ({ page }) => {
  await open(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Compute policies");
  await expect(row(page, "analytics")).toContainText("Sizes: XS and S");
  await expect(row(page, "analytics")).toContainText("Idle stop from 5 minutes to 1 hour");
  await expect(row(page, "analytics")).toContainText("Only for: SQL and Notebooks");
  // Not a member of the workspace: only the id is known.
  await expect(row(page, NIGHTLY.id)).toContainText("Idle stop of 15 minutes or shorter");
});

test("the computes outside their owner's policy are listed with the reason", async ({ page }) => {
  await open(page);
  const outside = page.getByRole("region", { name: "Computes outside their policy" }).getByRole("row", {
    name: "analytics-wh",
  });
  await expect(outside).toContainText("Its size is not allowed");
  await expect(outside).toContainText("It never stops when idle");
});

test("a report that cannot be read leaves the policies in place", async ({ page }) => {
  await open(page, { [`GET ${POLICIES}/compliance`]: { status: 400, json: ERROR("INVALID_PARAMETER_VALUE") } });
  await expect(row(page, "analytics")).toBeVisible();
  await expect(page.getByRole("button", { name: "Try again" })).toBeVisible();
});

test("a new policy sends every limit once, and the preview follows the form", async ({ page }) => {
  const stubs = await open(page, { [`POST ${POLICIES}`]: { status: 201, json: { ...TEAM, id: "cpl_new" } } });
  await choose(page, "data", "data-eng");
  const form = newForm(page);
  const preview = form.getByRole("region", { name: "What data-eng can do" });
  await expect(preview).toContainText("Any size");
  await form.getByRole("checkbox", { name: "Allow only some sizes" }).check();
  await form.getByRole("group", { name: "Allowed sizes" }).getByRole("checkbox").first().check();
  await form.getByRole("textbox", { name: "Shortest idle stop, in minutes" }).fill("5");
  await form.getByRole("textbox", { name: "Longest idle stop, in minutes" }).fill("60");
  await form.getByRole("textbox", { name: "Computes at once" }).fill("2");
  await expect(preview).toContainText("Sizes: XS");
  await expect(preview).toContainText("Idle stop from 5 minutes to 1 hour");
  await expect(preview).toContainText("2 computes at a time");
  await form.getByRole("button", { name: "Make policy" }).click();
  await expect(page.getByRole("status").filter({ hasText: "The policy of data-eng is in force." })).toBeVisible();
  await expect(form).toHaveCount(0);
  const [sent, ...more] = sentTo(stubs, "POST", POLICIES);
  expect(more).toEqual([]);
  expect(sent.request.postDataJSON()).toEqual({
    subject: expect.stringMatching(/^team_/),
    sizes_allowed: ["XS"],
    max_size: null,
    idle_min: 300,
    idle_max: 3600,
    never_allowed: false,
    max_computes: 2,
    profiles_allowed: null,
  });
  expect(sent.request.headers()["idempotency-key"]).toBeTruthy();
});

test("a policy for nobody, or with a wrong limit, is not sent", async ({ page }) => {
  const stubs = await open(page);
  await page.getByRole("button", { name: "New policy" }).click();
  const form = newForm(page);
  await form.getByRole("textbox", { name: "Computes at once" }).fill("many");
  await form.getByRole("button", { name: "Make policy" }).click();
  await expect(form.getByText("Search and choose a team, a person or a service principal.")).toBeVisible();
  await expect(form.getByText("Type a whole number, 0 or more, or leave it empty.")).toBeVisible();
  await expect(form.getByRole("searchbox")).toBeFocused();
  expect(sentTo(stubs, "POST", POLICIES)).toEqual([]);
});

test("someone who already has a policy is said by name", async ({ page }) => {
  await open(page, { [`POST ${POLICIES}`]: { status: 409, json: ERROR("RESOURCE_CONFLICT") } });
  await choose(page, "ana", "analytics");
  await newForm(page).getByRole("button", { name: "Make policy" }).click();
  await expect(page.getByRole("alert")).toContainText("analytics already has a compute policy in this workspace.");
});

test("a change takes a limit away with null, against the version it was opened at", async ({ page }) => {
  const stubs = await open(page, { [`PATCH ${POLICIES}/${TEAM.id}`]: { json: { ...TEAM, version: 4 } } });
  await press(page, "Edit", "analytics");
  const form = page.getByRole("dialog", { name: "Edit the policy of analytics" });
  await form.getByRole("checkbox", { name: "Allow only some sizes" }).uncheck();
  await form.getByRole("textbox", { name: "Computes at once" }).fill("");
  await form.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("status").filter({ hasText: "The policy of analytics is saved." })).toBeVisible();
  const [sent] = sentTo(stubs, "PATCH", `${POLICIES}/${TEAM.id}`);
  expect(sent.request.headers()["if-match"]).toBe('"3"');
  expect(sent.request.postDataJSON()).toEqual({
    sizes_allowed: null,
    max_size: null,
    idle_min: 300,
    idle_max: 3600,
    never_allowed: false,
    max_computes: null,
    profiles_allowed: ["sql", "notebook"],
  });
});

test("a policy changed meanwhile is not overwritten: the current version can be loaded", async ({ page }) => {
  await open(page, { [`PATCH ${POLICIES}/${TEAM.id}`]: { status: 412, json: ERROR("PRECONDITION_FAILED") } });
  await press(page, "Edit", "analytics");
  const form = page.getByRole("dialog", { name: "Edit the policy of analytics" });
  await form.getByRole("textbox", { name: "Computes at once" }).fill("9");
  await form.getByRole("button", { name: "Save" }).click();
  await expect(form.getByRole("alert")).toContainText("Someone changed the policy of analytics");
  await form.getByRole("button", { name: "Load the current version" }).click();
  await expect(form.getByRole("textbox", { name: "Computes at once" })).toHaveValue("5");
  await expect(form.getByRole("alert")).toHaveCount(0);
});

test("Delete asks first and sends the version", async ({ page }) => {
  const stubs = await open(page, { [`DELETE ${POLICIES}/${TEAM.id}`]: { status: 204 } });
  await press(page, "Delete", "analytics");
  const dialog = page.getByRole("dialog", { name: "Delete the policy of analytics?" });
  await fitsEverywhere(page, dialog, { modal: true });
  expect(sentTo(stubs, "DELETE", `${POLICIES}/${TEAM.id}`)).toEqual([]);
  await dialog.getByRole("button", { name: "Delete" }).click();
  await expect(page.getByRole("status").filter({ hasText: "The policy of analytics is deleted." })).toBeVisible();
  const [sent] = sentTo(stubs, "DELETE", `${POLICIES}/${TEAM.id}`);
  expect(sent.request.headers()["if-match"]).toBe('"3"');
});

test("the form and the lists fit every screen size, light and dark", async ({ page }) => {
  test.slow();
  await open(page);
  await fitsEverywhere(page, page.getByRole("region", { name: "Compute policies" }));
  await fitsEverywhere(page, page.getByRole("region", { name: "Computes outside their policy" }).last());
  await choose(page, "ana", "analytics");
  await newForm(page).getByRole("checkbox", { name: "Allow only some sizes" }).check();
  await newForm(page).getByRole("checkbox", { name: "Allow only some kinds of work" }).check();
  await fitsEverywhere(page, newForm(page), { modal: true });
  await newForm(page).getByRole("button", { name: "Cancel" }).click();
  await expect(newForm(page)).toHaveCount(0);
  await expect(page.getByRole("button", { name: "New policy" })).toBeFocused();
});
