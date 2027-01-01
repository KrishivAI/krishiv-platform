// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Budgets page: how each budget's month stands and its alerts; a new budget checked and sent once; a name taken,
// a change made meanwhile and a person who may not, each in the page's words; Delete asking first; the empty list,
// no access, and one status that fails alone.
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

const PAGE = "/w/acme/usage/budgets";
const API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/budgets";
const RIGHTS = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities";
const ADMIN = { json: CAPABILITIES_BUDGETS };
const MEMBER = { json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, budget: [] } } };
const TEAM = { ...BUDGETS.items[2] };

/** The page as an admin of the workspace, unless `overrides` has other rights. */
async function open(page: Page, overrides: Overrides = {}) {
  overrides[RIGHTS] ??= ADMIN;
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(PAGE);
  await stubs.settled();
  return stubs;
}
const sentTo = (stubs: Awaited<ReturnType<typeof open>>, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);
const row = (page: Page, name: string) => page.getByRole("rowgroup", { name });
/** Picks an action of a budget's menu. */
async function fromMenu(page: Page, name: string, action: "Edit" | "Delete") {
  await page.getByRole("button", { name: `More actions: ${name}` }).click();
  await page.getByRole("menuitem", { name: action }).click();
}
const alertsOf = (page: Page, name: string) => page.getByRole("list", { name: `Alerts of ${name}` });

async function newBudget(page: Page) {
  await page.getByRole("button", { name: "New budget" }).click();
  const form = page.getByRole("form", { name: "New budget" });
  await expect(form.getByLabel("Name")).toBeFocused();
  return form;
}

test("each budget says what it counts and how its month stands", async ({ page }) => {
  await open(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Budgets");
  await expect(page.getByText("Budgets alert, and can stop running queries.")).toBeVisible();
  await expect(page.getByRole("columnheader")).toHaveText(["Name", "Used this month", "Forecast", "State", "Actions"]);
  await expect(page.locator(".bu-grid tbody")).toHaveCount(4);

  const all = row(page, "Whole workspace");
  await expect(all).toContainText("The whole workspace");
  await expect(all).toContainText("Under");
  await expect(all).toContainText("5,880 of 12,000 core hours");
  await expect(all).toContainText("49%");
  await expect(all).toContainText("6,310 core hours");
  await expect(all.getByRole("button", { name: "Alerts:" })).toHaveCount(0);

  const team = row(page, "Team data-eng");
  await expect(team.locator(".k-badge")).toHaveText("Over");
  await expect(team).toContainText("107%");
  await expect(team.getByRole("progressbar", { name: "Used of Team data-eng" })).toHaveAttribute("value", "100");

  const tag = row(page, "Nightly project");
  await expect(tag).toContainText("Tag project = nightly");
  await expect(tag.locator(".k-badge")).toHaveText(["Tag not declared", "On its way over"]);
  await expect(tag).toContainText("Reaches the amount on Nov 30, 2026");
});

test("a month that has used less than 1 core hour does not say 0", async ({ page }) => {
  const now = BUDGET_STATUS.find((s) => s.budget_id === TEAM.id);
  await open(page, { [`GET ${API}/${TEAM.id}/status`]: { json: { ...now, spent: 0 } } });
  await expect(row(page, "Team data-eng")).toContainText("Less than 1 core hour of 2,000 core hours");
});

test("a size with no rate leaves the use unknown, with no figure and no bar", async ({ page }) => {
  await open(page);
  const etl = row(page, "etl-m in money");
  await expect(etl.locator(".k-badge")).toHaveText("Not known");
  await expect(etl).toContainText("Amount for a month: 500,000 (cost)");
  await expect(etl).toContainText("The use cannot be worked out: no rate for the sizes M.");
  await expect(etl.getByRole("progressbar")).toHaveCount(0);
});

test("a row says how many alerts it has, and opens them by keyboard, newest first", async ({ page }) => {
  await open(page);
  const button = page.getByRole("button", { name: "Alerts: 4, of Nightly project" });
  await expect(button).toHaveAttribute("aria-expanded", "false");
  await expect(alertsOf(page, "Nightly project")).toHaveCount(0);
  await button.focus();
  await page.keyboard.press("Enter");
  await expect(button).toHaveAttribute("aria-expanded", "true");
  await expect(alertsOf(page, "Nightly project").getByRole("listitem")).toHaveText([
    /^Nov 27, 2026\s*On its way past the amount$/,
    /^Nov 25, 2026\s*Passed 80% of the amount$/,
    /^Nov 18, 2026\s*An unusual day: Nov 17, 2026$/,
    /^Nov 17, 2026\s*Passed 50% of the amount$/,
  ]);
  await page.keyboard.press("Enter");
  await expect(alertsOf(page, "Nightly project")).toHaveCount(0);
});

test("a press on a row opens its alerts, and one on its buttons does not", async ({ page }) => {
  await open(page);
  const tag = row(page, "Nightly project");
  await tag.getByText("Tag project = nightly").click();
  await expect(alertsOf(page, "Nightly project")).toBeVisible();
  await tag.getByText("Tag project = nightly").click();
  await expect(alertsOf(page, "Nightly project")).toHaveCount(0);
  await fromMenu(page, "Nightly project", "Delete");
  await page.getByRole("dialog").getByRole("button", { name: "Cancel" }).click();
  await expect(alertsOf(page, "Nightly project")).toHaveCount(0);
});

test("a member reads the budgets and their alerts, with nothing to change them", async ({ page }) => {
  await open(page, { [RIGHTS]: MEMBER });
  await expect(page.getByRole("columnheader")).toHaveText(["Name", "Used this month", "Forecast", "State"]);
  await page.getByRole("button", { name: "Alerts: 4, of Nightly project" }).click();
  await expect(alertsOf(page, "Nightly project")).toBeVisible();
  await expect(page.getByRole("button", { name: /^(New budget|More actions)/ })).toHaveCount(0);
  await fitsEverywhere(page, page.getByRole("region", { name: "Budgets" }));
});

test("what a month is and where alerts show is said on a press", async ({ page }) => {
  await open(page);
  const help = page.getByText("A month is a calendar month in UTC.");
  await expect(help).toBeHidden();
  await page.getByRole("button", { name: "Help: Budgets" }).click();
  await expect(help).toBeVisible();
  // The help lies over the page, so each is checked by itself.
  const panel = page.getByRole("dialog", { name: "Help: Budgets" });
  await fitsEverywhere(page, panel);
  await page.keyboard.press("Escape");
  await expect(panel).toBeHidden();
  await fitsEverywhere(page, page.locator(".k-page"));
});

test("a status of another month names it", async ({ page }) => {
  const now = BUDGET_STATUS.find((s) => s.budget_id === TEAM.id);
  await open(page, { [`GET ${API}/${TEAM.id}/status`]: { json: { ...now, month: "2026-10" } } });
  await expect(row(page, "Team data-eng")).toContainText("October 2026");
  await expect(row(page, "Whole workspace")).not.toContainText("November 2026");
});

test("the table fits every width, with its alerts open", async ({ page }) => {
  await open(page);
  await page.getByRole("button", { name: "Alerts: 4, of Nightly project" }).click();
  await fitsEverywhere(page, page.getByRole("region", { name: "Budgets" }));
});

test("a new budget is checked, then sent once with an Idempotency-Key", async ({ page }) => {
  const stubs = await open(page);
  const form = await newBudget(page);
  await form.getByLabel("What it counts").selectOption({ label: "One team" });
  await form.getByLabel("Alert at, in percent").fill("80, 80");
  await form.getByRole("button", { name: "Create budget" }).click();
  for (const said of [
    "Give the budget a name.",
    "Choose a team.",
    "Type a whole number from 1 to 5000000000.",
    "Type one to five different whole numbers from 1 to 1000, for example 50, 80, 100.",
  ])
    await expect(form.getByText(said)).toBeVisible();
  await expect(form.getByLabel("Name")).toBeFocused();
  expect(sentTo(stubs, "POST", API)).toHaveLength(0);

  await form.getByLabel("Name").fill("  Analysts  ");
  await form.getByLabel("Team", { exact: true }).selectOption({ label: "analytics" });
  await form.getByLabel("Amount for a month").fill("1500");
  await form.getByLabel("Alert at, in percent").fill("100, 75");
  await form.getByLabel("Alert on a day that used more than twice what its weekday usually does").uncheck();
  await form.getByRole("button", { name: "Create budget" }).click();
  await expect(form).toHaveCount(0);
  await expect(page.getByRole("button", { name: "New budget" })).toBeFocused();
  const sent = sentTo(stubs, "POST", API);
  expect(sent.map((s) => s.request.postDataJSON())).toEqual([
    {
      name: "Analysts",
      scope: { kind: "team", id: TEAMS.items[0]?.id },
      unit: "core_hours",
      amount: 1500,
      thresholds: [75, 100],
      forecast: true,
      anomaly: false,
    },
  ]);
  expect(await sent[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
});

test("a budget of a cost tag in money", async ({ page }) => {
  const stubs = await open(page);
  const form = await newBudget(page);
  await form.getByLabel("Name").fill("Project x");
  await form.getByLabel("What it counts").selectOption({ label: "One cost tag" });
  await form.getByLabel("Tag", { exact: true }).selectOption("project");
  await form.getByLabel("Value").fill("x");
  await form.getByLabel("Unit").selectOption({ label: "Cost" });
  await expect(form.getByText("Every compute size needs a rate.")).toBeVisible();
  await form.getByLabel("Amount for a month").fill("90000");
  await form.getByRole("button", { name: "Create budget" }).click();
  await expect(form).toHaveCount(0);
  expect(sentTo(stubs, "POST", API)[0]?.request.postDataJSON()).toMatchObject({
    scope: { kind: "tag", key: "project", value: "x" },
    unit: "cost",
    amount: 90000,
  });
});

test("a name taken, and what the server refuses, stay in the form", async ({ page }) => {
  const overrides: Overrides = { [`POST ${API}`]: { status: 409, json: ERROR("conflict") } };
  await open(page, overrides);
  const form = await newBudget(page);
  await form.getByLabel("Name").fill("Whole workspace");
  await form.getByLabel("Amount for a month").fill("10");
  await form.getByRole("button", { name: "Create budget" }).click();
  await expect(form.getByRole("alert")).toHaveText("This workspace already has a budget named Whole workspace.");
  await expect(form.getByLabel("Name")).toHaveValue("Whole workspace");
  await form.getByLabel("Name").fill("Another name");
  await expect(form.getByRole("alert")).toHaveText("This workspace already has a budget named Whole workspace.");
  overrides[`POST ${API}`] = {
    status: 400,
    json: ERROR("invalid_request", [{ field: "unit", problem: "The size XL has no rate." }]),
  };
  await form.getByRole("button", { name: "Create budget" }).click();
  await expect(form.getByRole("alert")).toHaveText("Unit: The size XL has no rate.");
  overrides[`POST ${API}`] = { status: 403, json: ERROR("forbidden") };
  await form.getByRole("button", { name: "Create budget" }).click();
  await expect(form.getByRole("alert")).toHaveText("Only an admin of this workspace can do this.");
});

test("a change names its version; one made meanwhile is said, and its values are loaded", async ({ page }) => {
  const at = `${API}/${TEAM.id}`;
  const overrides: Overrides = { [`PATCH ${at}`]: { status: 412, json: ERROR("precondition_failed") } };
  const stubs = await open(page, overrides);
  await fromMenu(page, "Team data-eng", "Edit");
  const form = page.getByRole("form", { name: "Edit Team data-eng" });
  await expect(form.getByLabel("Name")).toBeFocused();
  await expect(form.getByText("Team data-eng", { exact: true })).toBeVisible();
  await expect(form.getByLabel("Unit")).toHaveCount(0);
  await form.getByLabel("Amount for a month").fill("2500");
  await form.getByRole("button", { name: "Save" }).click();
  await expect(form.getByRole("alert")).toContainText("Someone else changed this budget after you opened it.");

  overrides[`GET ${API}`] = { status: 400, json: ERROR("invalid_request") };
  await form.getByRole("button", { name: "Load the current values" }).click();
  await expect(form.getByRole("alert")).toContainText("The current values could not be read.");
  await expect(form.getByLabel("Amount for a month")).toHaveValue("2500");
  await expect(row(page, "Whole workspace")).toBeVisible();
  overrides[`GET ${API}`] = {
    json: { items: BUDGETS.items.map((b) => (b.id === TEAM.id ? { ...b, amount: 2200, version: 4 } : b)) },
  };
  await form.getByRole("button", { name: "Load the current values" }).click();
  await expect(form.getByLabel("Amount for a month")).toHaveValue("2200");
  await expect(form.getByRole("alert")).toHaveCount(0);
  delete overrides[`PATCH ${at}`];
  await form.getByLabel("Amount for a month").fill("2500");
  await form.getByRole("button", { name: "Save" }).click();
  await expect(form).toHaveCount(0);
  await expect(page.getByRole("button", { name: "More actions: Team data-eng" })).toBeFocused();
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

test("Delete asks first, and the row goes", async ({ page }) => {
  const overrides: Overrides = {};
  const stubs = await open(page, overrides);
  await fromMenu(page, "Team data-eng", "Delete");
  const ask = page.getByRole("dialog", { name: "Delete the budget Team data-eng?" });
  await fitsEverywhere(page, ask, { modal: true });
  await ask.getByRole("button", { name: "Cancel" }).click();
  expect(sentTo(stubs, "DELETE", `${API}/${TEAM.id}`)).toHaveLength(0);
  overrides[`GET ${API}`] = { json: { items: BUDGETS.items.filter((b) => b.id !== TEAM.id) } };
  await fromMenu(page, "Team data-eng", "Delete");
  await ask.getByRole("button", { name: "Delete" }).click();
  await expect(row(page, "Team data-eng")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "New budget" })).toBeFocused();
  const sent = sentTo(stubs, "DELETE", `${API}/${TEAM.id}`);
  expect(await Promise.all(sent.map((s) => s.request.headerValue("If-Match")))).toEqual(['"3"']);
});

test("an alert of last month says its month", async ({ page }) => {
  const at = (month: string, percent: number) => ({
    month,
    kind: "threshold",
    threshold: percent,
    sent: false,
    at: "2026-11-01T00:20:00Z",
  });
  const now = BUDGET_STATUS.find((s) => s.budget_id === TEAM.id);
  await open(page, {
    [`GET ${API}/${TEAM.id}/status`]: { json: { ...now, alerts: [at("2026-11", 50), at("2026-10", 100)] } },
  });
  await page.getByRole("button", { name: "Alerts: 2, of Team data-eng" }).click();
  const alerts = alertsOf(page, "Team data-eng").getByRole("listitem");
  await expect(alerts.nth(0).locator("span")).toHaveText("Passed 50% of the amount");
  await expect(alerts.nth(1).locator("span")).toHaveText("Passed 100% of the amount (October 2026)");
});

test("no budgets yet is said", async ({ page }) => {
  await open(page, { [`GET ${API}`]: { json: { items: [] } } });
  await expect(page.getByText("No budgets yet")).toBeVisible();
  await expect(page.getByRole("button", { name: "New budget" })).toBeVisible();
});

test("a member with no budgets is told who makes them", async ({ page }) => {
  await open(page, { [RIGHTS]: MEMBER, [`GET ${API}`]: { json: { items: [] } } });
  await expect(page.getByText("An admin of this workspace makes budgets.")).toBeVisible();
});

test("a person the budgets are hidden from is told so, with no New budget", async ({ page }) => {
  await open(page, { [`GET ${API}`]: { status: 404, json: ERROR("not_found") } });
  await expect(page.getByText("Budgets are not available to you")).toBeVisible();
  await expect(page.getByRole("button", { name: "New budget" })).toHaveCount(0);
});

test("a status that fails leaves the other budgets alone", async ({ page }) => {
  await open(page, { [`GET ${API}/bud_all/status`]: { status: 500, json: ERROR("internal") } });
  await expect(row(page, "Whole workspace").getByRole("button", { name: "Try again" })).toBeVisible();
  await expect(row(page, "Team data-eng").locator(".k-badge")).toHaveText("Over");
});

/** The workspace's budget used up and stopping queries. */
const ALL = `${API}/bud_all`;
const STOPPING: Overrides = {
  [`GET ${API}`]: {
    json: { items: BUDGETS.items.map((b) => (b.id === "bud_all" ? { ...b, on_exceeded: "cancel_queries" } : b)) },
  },
  [`GET ${ALL}/status`]: {
    json: {
      ...BUDGET_STATUS[3],
      spent: 12_400,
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

test("a budget that stops queries says since when, how many, and what it cannot stop", async ({ page }) => {
  await open(page, STOPPING);
  const all = row(page, "Whole workspace");
  await expect(all).toContainText("Stops running queries when it is used up.");
  await expect(all).toContainText(/has stopped running queries since Nov 26, 2026, 3:30\sPM UTC/);
  await expect(all).toContainText("Queries stopped: 14");
  await expect(all).toContainText("Queries that could not be stopped: 1");
  await expect(all).toContainText("Left running because they load data: 2");
  await expect(all).toContainText("which it cannot stop: 3");
  await expect(all).toContainText("do not say what their queries use: etl-m.");
  await expect(row(page, "Team data-eng")).not.toContainText("Stops running queries");
  await fitsEverywhere(page, all);
});

test("stopping queries is asked for, with a warning when the budget is used up already", async ({ page }) => {
  const stubs = await open(page, { [`GET ${ALL}/status`]: { json: { ...BUDGET_STATUS[3], spent: 12_400 } } });
  await fromMenu(page, "Whole workspace", "Edit");
  const form = page.getByRole("form", { name: "Edit Whole workspace" });
  const stops = form.getByLabel("Stop running queries when it is used up");
  await expect(stops).not.toBeChecked();
  await expect(form.getByText("it is not a hard limit")).toBeVisible();
  await expect(form.getByRole("alert")).toHaveCount(0);
  await stops.check();
  await expect(form.getByRole("alert")).toContainText("This budget is used up already.");
  await form.getByLabel("Amount for a month").fill("20000");
  await expect(form.getByRole("alert")).toHaveCount(0);
  await form.getByRole("button", { name: "Save" }).click();
  await expect(form).toHaveCount(0);
  expect(sentTo(stubs, "PATCH", ALL)[0]?.request.postDataJSON()).toMatchObject({
    amount: 20_000,
    on_exceeded: "cancel_queries",
  });
});

test("only a budget of the workspace or a compute offers to stop queries", async ({ page }) => {
  await open(page);
  const form = await newBudget(page);
  const stops = form.getByLabel("Stop running queries when it is used up");
  const counts = form.getByLabel("What it counts");
  await expect(stops).toBeVisible();
  await counts.selectOption({ label: "One cost tag" });
  await expect(stops).toHaveCount(0);
  await counts.selectOption({ label: "One team" });
  await expect(stops).toHaveCount(0);
  await counts.selectOption({ label: "One compute" });
  await expect(stops).toBeVisible();
});

test("the Usage page names a budget that stops queries, and is quiet otherwise", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  const overrides = { ...STOPPING };
  const stubs = await stubApi(page, overrides);
  await page.goto("/w/acme/usage");
  await stubs.settled();
  await expect(page.getByText("because these budgets are used up: Whole workspace.")).toBeVisible();
  await expect(page.getByRole("link", { name: "See the budgets" })).toHaveAttribute("href", PAGE);
  overrides[`GET ${API}`] = { status: 403, json: ERROR("forbidden") };
  await page.reload();
  await stubs.settled();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Usage");
  await expect(page.getByRole("link", { name: "See the budgets" })).toHaveCount(0);
});
