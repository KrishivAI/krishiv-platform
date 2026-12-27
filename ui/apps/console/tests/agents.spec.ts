// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's agents: the list, making one, its owner, suspending and resuming, its credentials.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { nextPoll, runningClock, NOW, stubApi, type Overrides } from "./stubs";
import { AGENTS, CREDENTIALS, LOADER, MADE_SECRET, SALES, TRIAGE } from "./stubs-agents";
import { fitsEverywhere } from "./widths";

const LIST = "/api/v1/org/agents";
const PAGE = `/org/agents/${SALES}`;
const CREDENTIALS_TAB = `${PAGE}?tab=credentials`;
const DATA_ENG = "team_01jde6x3rgf8xsrbaebxn7q36b";
const SALES_AGENT = AGENTS.find((a) => a.id === SALES);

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
/** A refusal with the server's own class. */
const refused = (status: number, errorClass: string, message = "refused") => ({
  status,
  json: { error: { code: "conflict", class: errorClass, message, support_id: "stub-409" } },
});
const rows = (page: Page) => page.getByRole("region", { name: "Agents" }).locator("tbody tr");

/** Presses `action` in the "More actions" menu of `name`. */
async function choose(page: Page, name: string, action: string) {
  await page.getByRole("button", { name: `More actions: ${name}` }).click();
  await page.getByRole("menuitem", { name: action, exact: true }).click();
}

test("the list says who answers for each agent and what it is for, and opens one", async ({ page }) => {
  await open(page, "/org/agents");
  await expect(page.getByText("3 agents in the organization.")).toBeVisible();
  await expect(rows(page)).toHaveCount(3);
  const triage = rows(page).filter({ hasText: "ticket-triage" });
  await expect(triage).toContainText("analytics");
  await expect(triage).toContainText("Sorts support tickets by product");
  await expect(triage).toContainText("Suspended");
  await page.getByRole("link", { name: "sales-helper" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("sales-helper");
});

test("search and state work together, and one press clears both", async ({ page }) => {
  await open(page, "/org/agents");
  await page.getByRole("searchbox", { name: "Find an agent" }).fill("DATA-ENG");
  await expect(rows(page)).toHaveCount(1);
  await expect(rows(page)).toContainText("loader");
  await page.getByRole("button", { name: /^Suspended/ }).click();
  await expect(page.getByText("No agent matches.")).toBeVisible();
  await page.getByRole("button", { name: "Clear the filters" }).click();
  await expect(rows(page)).toHaveCount(3);
});

test("an organization without agents says so; a person who may not see them is told", async ({ page }) => {
  const overrides: Overrides = { [`GET ${LIST}`]: { json: { items: [], next_page_token: null } } };
  await open(page, "/org/agents", overrides);
  await expect(page.getByText("No agents yet")).toBeVisible();
  overrides[`GET ${LIST}`] = { status: 403, json: ERROR("forbidden") };
  await page.reload();
  await expect(page.getByText("Only organization admins manage agents")).toBeVisible();
  await expect(page.getByRole("button", { name: "New agent" })).toHaveCount(0);
});

test("a new agent needs a name, an owner and a purpose; it is made once and opened", async ({ page }) => {
  const stubs = await open(page, "/org/agents");
  await page.getByRole("button", { name: "New agent" }).click();
  await page.getByRole("button", { name: "Create agent" }).click();
  await expect(page.getByText("Enter a name.")).toBeVisible();
  await expect(page.getByText("Pick the person or team that answers for the agent.")).toBeVisible();
  await expect(page.getByText("Say what the agent is for.")).toBeVisible();
  await expect(page.getByRole("textbox", { name: "Name" })).toBeFocused();
  expect(sentTo(stubs, "POST", LIST)).toHaveLength(0);

  await page.getByRole("textbox", { name: "Name" }).fill(" forecaster ");
  await page.getByRole("combobox", { name: "Owner" }).selectOption({ label: "data-eng" });
  await page.getByRole("textbox", { name: "Purpose" }).fill("Forecasts demand");
  await page.getByRole("button", { name: "Create agent" }).click();
  await expect(page).toHaveURL(/\/org\/agents\/sp_/);
  await expect(page.getByRole("heading", { name: "forecaster", level: 1 })).toBeVisible();
  const sent = sentTo(stubs, "POST", LIST);
  expect(sent).toHaveLength(1);
  expect(sent[0]?.request.postDataJSON()).toEqual({
    name: "forecaster",
    owner: { kind: "team", id: DATA_ENG },
    purpose: "Forecasts demand",
  });
  expect(await sent[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
});

test("a name that is taken keeps what was typed", async ({ page }) => {
  await open(page, "/org/agents", { [`POST ${LIST}`]: refused(409, "KRISHIV_AGENT_NAME_TAKEN") });
  await page.getByRole("button", { name: "New agent" }).click();
  await page.getByRole("textbox", { name: "Name" }).fill("loader");
  await page.getByRole("combobox", { name: "Owner" }).selectOption({ label: "Priya Shah" });
  await page.getByRole("textbox", { name: "Purpose" }).fill("Loads");
  await page.getByRole("button", { name: "Create agent" }).click();
  await expect(page.getByRole("alert")).toContainText("There is already an agent named loader. Pick another name.");
  await expect(page.getByRole("textbox", { name: "Purpose" })).toHaveValue("Loads");
});

test("a change sends the version read and only the purpose and the software", async ({ page }) => {
  const stubs = await open(page, PAGE);
  await page.getByRole("button", { name: "Change", exact: true }).click();
  await expect(page.getByRole("textbox", { name: "Purpose" })).toHaveValue(SALES_AGENT?.purpose ?? "");
  await page.getByRole("textbox", { name: "Purpose" }).fill("Answers questions about returns");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText("sales-helper is changed.")).toBeVisible();
  const sent = sentTo(stubs, "PATCH", `${LIST}/${SALES}`);
  expect(sent[0]?.request.headers()["if-match"]).toBe('"3"');
  expect(sent[0]?.request.postDataJSON()).toMatchObject({ purpose: "Answers questions about returns" });
  expect(sent[0]?.request.postDataJSON()).not.toHaveProperty("name");
});

test("a change over another's shows what it is now, keeps what was typed and saves on the next press", async ({
  page,
}) => {
  const key = `PATCH ${LIST}/${SALES}`;
  const overrides: Overrides = { [key]: { status: 412, json: ERROR("precondition_failed") } };
  const stubs = await open(page, PAGE, overrides);
  await page.getByRole("button", { name: "Change", exact: true }).click();
  await page.getByRole("textbox", { name: "Purpose" }).fill("Mine");
  overrides[`GET ${LIST}/${SALES}`] = { json: { ...SALES_AGENT, purpose: "Theirs", version: 9 } };
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toContainText("Someone else changed sales-helper while you were typing.");
  await expect(page.getByRole("alert")).toContainText("Purpose: Theirs.");
  await expect(page.getByRole("textbox", { name: "Purpose" })).toHaveValue("Mine");
  delete overrides[key];
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText("sales-helper is changed.")).toBeVisible();
  expect(sentTo(stubs, "PATCH", `${LIST}/${SALES}`).map((x) => x.request.headers()["if-match"])).toEqual([
    '"3"',
    '"9"',
  ]);
});

test("a new owner is another one, and the credentials are read again because they have ended", async ({ page }) => {
  const stubs = await open(page, PAGE);
  await choose(page, "sales-helper", "Change owner");
  const form = page.getByRole("dialog", { name: "Change the owner" });
  await form.getByRole("combobox", { name: "Owner" }).selectOption({ label: "Priya Shah" });
  await form.getByRole("button", { name: "Change owner" }).click();
  await expect(form.getByText("Priya Shah already answers for this agent. Pick someone else.")).toBeVisible();
  expect(sentTo(stubs, "POST", `${LIST}/${SALES}:transfer`)).toHaveLength(0);
  const reads = sentTo(stubs, "GET", `${LIST}/${SALES}/credentials`).length;
  await form.getByRole("combobox", { name: "Owner" }).selectOption({ label: "data-eng" });
  await form.getByRole("button", { name: "Change owner" }).click();
  await expect(page.getByText("data-eng now answers for sales-helper. Its credentials have ended.")).toBeVisible();
  expect(sentTo(stubs, "POST", `${LIST}/${SALES}:transfer`)[0]?.request.postDataJSON()).toEqual({
    owner: { kind: "team", id: DATA_ENG },
  });
  await expect.poll(() => sentTo(stubs, "GET", `${LIST}/${SALES}/credentials`).length).toBeGreaterThan(reads);
});

test("suspending asks first, and sends the reason only when there is one", async ({ page }) => {
  const stubs = await open(page, PAGE);
  const path = `${LIST}/${SALES}:suspend`;
  const dialog = page.getByRole("dialog", { name: "Suspend sales-helper?" });
  await choose(page, "sales-helper", "Suspend");
  await fitsEverywhere(page, dialog, { modal: true });
  await dialog.getByRole("button", { name: "Cancel" }).click();
  expect(sentTo(stubs, "POST", path)).toHaveLength(0);
  await choose(page, "sales-helper", "Suspend");
  await dialog.getByRole("button", { name: "Suspend" }).click();
  await expect(page.getByText("sales-helper is suspended.")).toBeVisible();
  expect(sentTo(stubs, "POST", path)[0]?.request.postDataJSON()).toEqual({});
});

test("an agent an admin suspended says who and why, and is resumed with one press", async ({ page }) => {
  const stubs = await open(page, `/org/agents/${TRIAGE}`);
  await expect(page.getByText("Suspended by an organization admin.")).toBeVisible();
  await expect(page.getByText("Reason: Reads far more tables than it needs")).toBeVisible();
  await page.getByRole("button", { name: "Resume" }).click();
  await expect(page.getByText("ticket-triage is active again.")).toBeVisible();
  expect(sentTo(stubs, "POST", `${LIST}/${TRIAGE}:resume`)).toHaveLength(1);
});

test("an agent nobody can answer for is not resumed, and the page says what to do first", async ({ page }) => {
  await open(page, `/org/agents/${TRIAGE}`, {
    [`POST ${LIST}/${TRIAGE}:resume`]: refused(409, "KRISHIV_AGENT_NO_OWNER"),
  });
  await page.getByRole("button", { name: "Resume" }).click();
  await expect(page.getByRole("alert")).toContainText("Change the owner first.");
  await expect(page.getByText("Suspended by an organization admin.")).toBeVisible();
});

test("a delete sends the version read and goes back to the list; a stale one says so", async ({ page }) => {
  const key = `DELETE ${LIST}/${SALES}`;
  const overrides: Overrides = { [key]: { status: 412, json: ERROR("precondition_failed") } };
  const stubs = await open(page, PAGE, overrides);
  const dialog = page.getByRole("dialog", { name: "Delete the agent sales-helper?" });
  await choose(page, "sales-helper", "Delete");
  await fitsEverywhere(page, dialog, { modal: true });
  await dialog.getByRole("button", { name: "Delete" }).click();
  await expect(page.getByRole("alert")).toContainText("Someone else changed sales-helper since you opened it.");
  delete overrides[key];
  await choose(page, "sales-helper", "Delete");
  await dialog.getByRole("button", { name: "Delete" }).click();
  await expect(page).toHaveURL("/org/agents");
  expect(sentTo(stubs, "DELETE", `${LIST}/${SALES}`).at(-1)?.request.headers()["if-match"]).toBe('"3"');
});

test("a new credential shows its secret once; after Done it is nowhere on the page", async ({ page }) => {
  const stubs = await open(page, CREDENTIALS_TAB);
  await page.getByRole("button", { name: "New credential" }).click();
  await page.getByRole("button", { name: "Create credential" }).click();
  await expect(page.getByText("Copy the secret now. It is shown only once.")).toBeVisible();
  await expect(page.getByRole("textbox", { name: "Client secret" })).toHaveValue(MADE_SECRET);
  const sent = sentTo(stubs, "POST", `${LIST}/${SALES}/credentials`);
  expect(sent).toHaveLength(1);
  expect(await sent[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
  await page.getByRole("button", { name: "Done" }).click();
  await expect(page.getByRole("textbox", { name: "Client secret" })).toHaveCount(0);
  const kept = await page.evaluate(() => JSON.stringify([{ ...localStorage }, { ...sessionStorage }, history.state]));
  expect(kept).not.toContain(MADE_SECRET);
});

test("a read that fails while the secret is shown does not take it away", async ({ page }) => {
  const overrides: Overrides = {};
  await runningClock(page);
  const stubs = await stubApi(page, overrides);
  await page.goto(CREDENTIALS_TAB);
  await stubs.settled();
  await page.getByRole("button", { name: "New credential" }).click();
  await page.getByRole("button", { name: "Create credential" }).click();
  await expect(page.getByRole("textbox", { name: "Client secret" })).toHaveValue(MADE_SECRET);
  overrides[`GET ${LIST}/${SALES}`] = { status: 400, json: ERROR("invalid") };
  await nextPoll(page);
  await expect(page.getByRole("alert")).toBeVisible();
  await expect(page.getByRole("textbox", { name: "Client secret" })).toHaveValue(MADE_SECRET);
});

test("two credentials are as many as an agent has; deleting one makes room", async ({ page }) => {
  const overrides: Overrides = {};
  const stubs = await open(page, `/org/agents/${LOADER}?tab=credentials`, overrides);
  const [first, second] = CREDENTIALS[LOADER] ?? [];
  await expect(page.getByText("The agent has 2 live credentials already.")).toBeVisible();
  await expect(page.getByRole("button", { name: "New credential" })).toHaveCount(0);
  await page.getByRole("button", { name: `Delete the credential ${first?.client_id}` }).click();
  overrides[`GET ${LIST}/${LOADER}/credentials`] = { json: { items: [second], next_page_token: null } };
  const dialog = page.getByRole("dialog", { name: "Delete this credential?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await dialog.getByRole("button", { name: "Delete" }).click();
  await expect(page.getByText(`The credential ${first?.client_id} is deleted.`)).toBeVisible();
  expect(sentTo(stubs, "DELETE", `${LIST}/${LOADER}/credentials/${first?.id}`)).toHaveLength(1);
  await expect(page.getByRole("button", { name: "New credential" })).toBeVisible();
});

test("a secret shown once stays while the other tab is read", async ({ page }) => {
  await open(page, CREDENTIALS_TAB);
  await page.getByRole("button", { name: "New credential" }).click();
  await page.getByRole("button", { name: "Create credential" }).click();
  await expect(page.getByRole("textbox", { name: "Client secret" })).toHaveValue(MADE_SECRET);
  await page.getByRole("navigation", { name: "Views of the agent" }).getByRole("link", { name: "Overview" }).click();
  await expect(page.getByRole("textbox", { name: "Client secret" })).toBeHidden();
  await page.getByRole("link", { name: "Credentials", exact: true }).click();
  await expect(page.getByRole("textbox", { name: "Client secret" })).toHaveValue(MADE_SECRET);
});

test("History in the menu opens the audit log at this agent", async ({ page }) => {
  await open(page, PAGE);
  await choose(page, "sales-helper", "History");
  await expect(page).toHaveURL(new RegExp(`/org/audit\\?object_kind=agent&object_id=${SALES}`));
});

test("an id that is none of the organization's agents says so", async ({ page }) => {
  await open(page, "/org/agents/sp_none");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("No such agent");
});

test("the next poll reads the agent and its credentials again", async ({ page }) => {
  const overrides: Overrides = {};
  await runningClock(page);
  const stubs = await stubApi(page, overrides);
  await page.goto(PAGE);
  await stubs.settled();
  overrides[`GET ${LIST}/${SALES}`] = { json: { ...SALES_AGENT, state: "suspended", suspended_as: "owner" } };
  await nextPoll(page);
  await expect(page.getByText("Suspended by its owner.")).toBeVisible();
  const reads = sentTo(stubs, "GET", `${LIST}/${SALES}/credentials`).length;
  await nextPoll(page);
  await expect.poll(() => sentTo(stubs, "GET", `${LIST}/${SALES}/credentials`).length).toBeGreaterThan(reads);
});
