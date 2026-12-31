// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The budgets: a new one from the Usage page, checked and sent once; one budget's page with how its month stands and
// what happened; a change that names its version; Delete asking first; and who may see and change them.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import {
  BUDGET_STATUS,
  BUDGETS,
  CAPABILITIES,
  CAPABILITIES_BUDGETS,
  NOW,
  stubApi,
  TEAMS,
  type Overrides,
} from "./stubs";
import { fitsEverywhere } from "./widths";

const USAGE_PAGE = "/w/acme/usage";
const API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/budgets";
const RIGHTS = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities";
const MEMBER = {
  json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, budget: [] } },
};
const TEAM = { ...BUDGETS.items[2] };
const ALL = `${API}/bud_all`;
const STOPPING: Overrides = {
  [`GET ${API}`]: {
    json: { items: BUDGETS.items.map((b) => (b.id === "bud_all" ? { ...b, on_exceeded: "cancel_queries" } : b)) },
  },
  [`GET ${ALL}/status`]: {
    json: {
      ...BUDGET_STATUS[3],
      spent: 12_400,
      forecast: 13_300,
      stopping_since: "2026-11-26T15:30:00Z",
      cancelled: 14,
      failed: 1,
      not_cancellable: 2,
      last_cancel_at: "2026-11-27T08:05:00Z",
      without_statement: 3,
      no_progress: ["etl-m"],
    },
  },
};

/** A page as an admin, unless `overrides` has other rights. */
async function open(page: Page, overrides: Overrides = {}, path = USAGE_PAGE) {
  overrides[RIGHTS] ??= { json: CAPABILITIES_BUDGETS };
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
  await stubs.settled();
  return stubs;
}
const openOne = (page: Page, id: string, overrides: Overrides = {}) =>
  open(page, overrides, `${USAGE_PAGE}/budgets/${id}`);
const sentTo = (stubs: Awaited<ReturnType<typeof open>>, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);

async function newBudget(page: Page) {
  await page.getByRole("button", { name: "New budget" }).click();
  const form = page.getByRole("dialog", { name: "New budget" });
  await expect(form).toBeVisible();
  return form;
}

test("a new budget is checked, then sent once with an Idempotency-Key", async ({ page }) => {
  const stubs = await open(page);
  const form = await newBudget(page);
  await form.getByLabel("For", { exact: true }).selectOption({ label: "analytics" });
  await form.getByRole("button", { name: "Save" }).click();
  await expect(form.getByText("Type a whole number from 1 to 5000000000.")).toBeVisible();
  expect(sentTo(stubs, "POST", API)).toHaveLength(0);
  await form.getByLabel("Core hours a month").fill("1500");
  await form.getByRole("button", { name: "Save" }).click();
  await expect(form).toHaveCount(0);
  await expect(page.getByRole("button", { name: "New budget" })).toBeFocused();
  const sent = sentTo(stubs, "POST", API);
  expect(sent.map((s) => s.request.postDataJSON())).toEqual([
    {
      name: "analytics",
      scope: { kind: "team", id: TEAMS.items[0]?.id },
      unit: "core_hours",
      amount: 1500,
      thresholds: [80, 100],
      forecast: true,
      anomaly: true,
    },
  ]);
  expect(await sent[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
});

test("a budget of a cost tag in money needs the tag's value", async ({ page }) => {
  const stubs = await open(page);
  const form = await newBudget(page);
  await form.getByLabel("For", { exact: true }).selectOption({ label: "project" });
  await form.getByRole("radio", { name: "Cost" }).check();
  await form.getByLabel("Cost a month").fill("90000");
  await form.getByRole("button", { name: "Save" }).click();
  await expect(form.getByText("Type the tag's value.")).toBeVisible();
  await form.getByLabel("Value").fill("x");
  await form.getByRole("button", { name: "Save" }).click();
  await expect(form).toHaveCount(0);
  expect(sentTo(stubs, "POST", API)[0]?.request.postDataJSON()).toMatchObject({
    name: "project = x",
    scope: { kind: "tag", key: "project", value: "x" },
    unit: "cost",
    amount: 90000,
  });
});

test("a name taken asks for another, and what the server refuses stays in the window", async ({ page }) => {
  const overrides: Overrides = { [`POST ${API}`]: { status: 409, json: ERROR("conflict") } };
  const stubs = await open(page, overrides);
  const form = await newBudget(page);
  await form.getByLabel("Core hours a month").fill("10");
  await form.getByRole("button", { name: "Save" }).click();
  await expect(form.getByText("There is already a budget named acme.")).toBeVisible();
  await expect(form.getByLabel("Name")).toHaveValue("acme");
  await form.getByLabel("Name").fill("Another name");
  overrides[`POST ${API}`] = {
    status: 400,
    json: ERROR("invalid_request", [{ field: "unit", problem: "The size XL has no rate." }]),
  };
  await form.getByRole("button", { name: "Save" }).click();
  await expect(form.getByRole("alert")).toContainText("Counted in: The size XL has no rate.");
  overrides[`POST ${API}`] = { status: 403, json: ERROR("forbidden") };
  await form.getByRole("button", { name: "Save" }).click();
  await expect(form.getByRole("alert")).toContainText("Only an admin can do this.");
  expect(sentTo(stubs, "POST", API).at(-1)?.request.postDataJSON()).toMatchObject({ name: "Another name" });
});

test("only a budget of everything or a compute offers to stop queries", async ({ page }) => {
  await open(page);
  const form = await newBudget(page);
  const stops = form.getByRole("radio", { name: "Stop running queries" });
  const counts = form.getByLabel("For", { exact: true });
  await expect(stops).toBeVisible();
  await counts.selectOption({ label: "project" });
  await expect(stops).toHaveCount(0);
  await counts.selectOption({ label: "analytics" });
  await expect(stops).toHaveCount(0);
  const compute = await counts.locator('option[value^="compute:"]').first().getAttribute("value");
  await counts.selectOption(compute);
  await expect(stops).toBeVisible();
  await fitsEverywhere(page, form, { modal: true });
});

test("a budget's page says what is used, what then happens, and what happened", async ({ page }) => {
  await openOne(page, "bud_nightly", {
    [`GET ${API}`]: { json: { items: BUDGETS.items.map((b) => ({ ...b, scope_state: "active" })) } },
  });
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Nightly project");
  await expect(page.getByText("851 of 900 core hours in November")).toBeVisible();
  await expect(page.getByRole("progressbar", { name: "94 percent used" })).toBeVisible();
  await expect(page.getByText("Will be used up on about November 30")).toBeVisible();
  const facts = page.getByRole("list", { name: "Nightly project" });
  await expect(facts).toContainText("Queries keep running, and a warning shows here");
  await expect(facts).toContainText("About 932 core hours");
  await expect(page.getByRole("list", { name: "What happened" }).getByRole("listitem")).toHaveCount(4);
  await fitsEverywhere(page, page.locator(".k-page"));
  await page.getByRole("link", { name: "Usage", exact: true }).last().click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Usage");
});

test("a size with no rate leaves the use unknown, with no figure and no bar", async ({ page }) => {
  await openOne(page, "bud_etl");
  await expect(page.getByText("The use cannot be worked out: no rate for the sizes M.")).toBeVisible();
  await expect(page.getByRole("progressbar")).toHaveCount(0);
  await expect(page.getByText("By the end of the month")).toHaveCount(0);
});

test("a use that cannot be read says so and can be read again", async ({ page }) => {
  const overrides: Overrides = { [`GET ${ALL}/status`]: { status: 400, json: ERROR("invalid_request") } };
  await openOne(page, "bud_all", overrides);
  await expect(page.getByRole("alert")).toContainText("What is used could not be read");
  delete overrides[`GET ${ALL}/status`];
  await page.getByRole("alert").getByRole("button").first().click();
  await expect(page.getByText("5,880 of 12,000 core hours in November")).toBeVisible();
});

test("a month that has used less than 1 core hour does not say 0 in the list", async ({ page }) => {
  await open(page, { [`GET ${ALL}/status`]: { json: { ...BUDGET_STATUS[3], spent: 0 } } });
  const all = page.getByRole("list", { name: "Budgets" }).getByRole("listitem").filter({ hasText: "Everything" });
  await expect(all).toContainText("Less than 1 core hour used");
});

test("an alert of last month says its month", async ({ page }) => {
  const at = (month: string, percent: number, when: string) => ({
    month,
    kind: "threshold",
    threshold: percent,
    sent: false,
    at: when,
  });
  const now = BUDGET_STATUS.find((s) => s.budget_id === TEAM.id);
  const alerts = [at("2026-10", 100, "2026-10-29T00:20:00Z"), at("2026-11", 50, "2026-11-11T00:20:00Z")];
  await openOne(page, "bud_team", { [`GET ${API}/${TEAM.id}/status`]: { json: { ...now, alerts } } });
  const rows = page.getByRole("list", { name: "What happened" }).getByRole("listitem");
  await expect(rows.nth(0)).toContainText("Passed 50% of the amount");
  await expect(rows.nth(0)).toContainText("November 11");
  await expect(rows.nth(1)).toContainText("Passed 100% of the amount (October)");
});

test("a budget that stops queries says since when, how many, and what it cannot stop", async ({ page }) => {
  await openOne(page, "bud_all", STOPPING);
  const box = page.getByRole("main").getByRole("listitem").filter({ hasText: "This budget is used up" });
  await expect(box).toContainText("This budget is used up");
  await expect(box).toContainText(/since November 26 at 03:30\sPM UTC/);
  await expect(box).toContainText("14 queries stopped");
  await expect(box).toContainText("1 query could not be stopped.");
  await expect(box).toContainText("2 queries are left running because they load data.");
  await expect(box).toContainText("3 running queries did not come through the console or an agent");
  await expect(box).toContainText("do not say what their queries use: etl-m.");
  await fitsEverywhere(page, page.locator(".k-page"));
});

test("stopping queries is asked for, with a warning when the budget is used up already", async ({ page }) => {
  const stubs = await openOne(page, "bud_all", {
    [`GET ${ALL}/status`]: { json: { ...BUDGET_STATUS[3], spent: 12_400, forecast: 13_300 } },
  });
  await page.getByRole("button", { name: "Change", exact: true }).click();
  const form = page.getByRole("dialog", { name: "Change Everything" });
  await expect(form.getByRole("radio", { name: "Queries keep running" })).toBeChecked();
  const warned = form.getByText("This budget is used up already");
  await expect(warned).toHaveCount(0);
  await form.getByRole("radio", { name: "Stop running queries" }).check();
  await expect(warned).toBeVisible();
  await form.getByLabel("Core hours a month").fill("20000");
  await expect(warned).toHaveCount(0);
  await form.getByRole("button", { name: "Save" }).click();
  await expect(form).toHaveCount(0);
  expect(sentTo(stubs, "PATCH", ALL)[0]?.request.postDataJSON()).toMatchObject({
    amount: 20_000,
    on_exceeded: "cancel_queries",
  });
});

test("a change names its version; one made meanwhile is said, and its values are loaded", async ({ page }) => {
  const at = `${API}/${TEAM.id}`;
  const overrides: Overrides = { [`PATCH ${at}`]: { status: 412, json: ERROR("precondition_failed") } };
  const stubs = await openOne(page, "bud_team", overrides);
  await page.getByRole("button", { name: "Change", exact: true }).click();
  const form = page.getByRole("dialog", { name: "Change Team data-eng" });
  await form.getByLabel("Core hours a month").fill("2500");
  await form.getByRole("button", { name: "Save" }).click();
  await expect(form.getByRole("alert")).toContainText("Someone else changed this budget after you opened it.");

  overrides[`GET ${API}`] = { status: 400, json: ERROR("invalid_request") };
  await form.getByRole("button", { name: "Load the current values" }).click();
  await expect(form.getByRole("alert")).toContainText("The current values could not be read.");
  await expect(form.getByLabel("Core hours a month")).toHaveValue("2500");
  overrides[`GET ${API}`] = {
    json: { items: BUDGETS.items.map((b) => (b.id === TEAM.id ? { ...b, amount: 2200, version: 4 } : b)) },
  };
  await form.getByRole("button", { name: "Load the current values" }).click();
  await expect(form.getByLabel("Core hours a month")).toHaveValue("2200");
  await expect(form.getByRole("alert")).toHaveCount(0);
  delete overrides[`PATCH ${at}`];
  await form.getByLabel("Core hours a month").fill("2500");
  await form.getByRole("button", { name: "Save" }).click();
  await expect(form).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Change", exact: true })).toBeFocused();
  const sent = sentTo(stubs, "PATCH", at);
  expect(await Promise.all(sent.map((s) => s.request.headerValue("If-Match")))).toEqual(['"3"', '"4"']);
  expect(sent[1]?.request.postDataJSON()).toEqual({
    name: "Team data-eng",
    amount: 2500,
    thresholds: [50, 80, 100],
    forecast: true,
    anomaly: true,
  });
});

test("Delete asks first, then leads back to Usage", async ({ page }) => {
  const at = `${API}/${TEAM.id}`;
  const overrides: Overrides = { [`DELETE ${at}`]: { status: 412, json: ERROR("precondition_failed") } };
  const stubs = await openOne(page, "bud_team", overrides);
  const ask = page.getByRole("dialog", { name: "Delete the budget Team data-eng?" });
  await page.getByRole("button", { name: "Delete" }).click();
  await fitsEverywhere(page, ask, { modal: true });
  await ask.getByRole("button", { name: "Cancel" }).click();
  expect(sentTo(stubs, "DELETE", at)).toHaveLength(0);

  await page.getByRole("button", { name: "Delete" }).click();
  await ask.getByRole("button", { name: "Delete" }).click();
  await expect(page.getByRole("alert")).toContainText("Someone changed this budget after you opened the page.");
  // Deleted by someone else in the meantime: it is gone, as was asked.
  overrides[`DELETE ${at}`] = { status: 404, json: ERROR("not_found") };
  overrides[`GET ${API}`] = { json: { items: BUDGETS.items.filter((b) => b.id !== TEAM.id) } };
  await page.getByRole("button", { name: "Delete" }).click();
  await ask.getByRole("button", { name: "Delete" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/usage$/);
  await expect(page.getByRole("list", { name: "Budgets" })).not.toContainText("Team data-eng");
  const sent = sentTo(stubs, "DELETE", at);
  expect(await Promise.all(sent.map((s) => s.request.headerValue("If-Match")))).toEqual(['"3"', '"3"']);
});

test("a member reads the budgets, with nothing to change them", async ({ page }) => {
  await open(page, { [RIGHTS]: MEMBER });
  await expect(page.getByRole("button", { name: "New budget" })).toHaveCount(0);
  await page.getByRole("link", { name: "Team data-eng" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Team data-eng");
  await expect(page.getByRole("list", { name: "What happened" })).toBeVisible();
  for (const name of ["Change", "Delete"]) await expect(page.getByRole("button", { name, exact: true })).toHaveCount(0);
});

test("no budgets yet is said to who makes them, and to who does not", async ({ page }) => {
  const overrides: Overrides = { [`GET ${API}`]: { json: { items: [] } } };
  await open(page, overrides);
  await expect(page.getByText("None yet. A budget shows a warning here")).toBeVisible();
  overrides[RIGHTS] = MEMBER;
  await page.reload();
  await expect(page.getByText("None of your teams has one.")).toBeVisible();
});

test("someone the budgets are hidden from sees no part for them, and one's address says so", async ({ page }) => {
  const overrides: Overrides = { [`GET ${API}`]: { status: 403, json: ERROR("forbidden") } };
  await open(page, overrides);
  await expect(page.getByRole("list", { name: "Used by" })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Budgets" })).toHaveCount(0);
  await page.goto(`${USAGE_PAGE}/budgets/bud_all`);
  await expect(page.getByRole("heading", { name: "You cannot see budgets here" })).toBeVisible();
});

test("a budget that is gone says so, and the old list's address leads to Usage", async ({ page }) => {
  await openOne(page, "bud_gone");
  await expect(page.getByRole("heading", { name: "This budget is not here" })).toBeVisible();
  await page.goto(`${USAGE_PAGE}/budgets`);
  await expect(page).toHaveURL(/\/w\/acme\/usage$/);
});
