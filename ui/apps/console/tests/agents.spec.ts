// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's agents: the list, making one, its owner, suspending and resuming, its credentials.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { nextPoll, runningClock, NOW, stubApi, WORKSPACE, type Overrides } from "./stubs";
import { AGENTS, CREDENTIALS, LOADER, MADE, MADE_SECRET, SALES, TRIAGE } from "./stubs-agents";
import { fitsEverywhere } from "./widths";

const LIST = "/api/v1/org/agents";
const PAGE = `/org/agents/${SALES}`;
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
/** The window of a new service account, for an AI agent. */
async function newAgent(page: Page) {
  await page.getByRole("button", { name: "New" }).click();
  const dialog = page.getByRole("dialog", { name: "New service account" });
  await dialog.getByRole("radio", { name: "An AI agent" }).check();
  return dialog;
}

/** Presses `action` in the "More actions" menu of `name`. */
async function choose(page: Page, name: string, action: string) {
  await page.getByRole("button", { name: `More actions: ${name}` }).click();
  await page.getByRole("menuitem", { name: action, exact: true }).click();
}

test("a new agent needs a name, an owner and a purpose; it is made once and opened", async ({ page }) => {
  const stubs = await open(page, "/org/service-principals", {
    [`GET ${LIST}/${MADE}`]: { json: { ...AGENTS[0], id: MADE, name: "forecaster" } },
    [`GET ${LIST}/${MADE}/credentials`]: { json: { items: [] } },
  });
  const dialog = await newAgent(page);
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(dialog.getByText("Enter a name.")).toBeVisible();
  await expect(dialog.getByText("Pick the person or team that answers for the agent.")).toBeVisible();
  await expect(dialog.getByText("Say what the agent is for.")).toBeVisible();
  await expect(dialog.getByRole("textbox", { name: "Name" })).toBeFocused();
  await fitsEverywhere(page, dialog, { modal: true });
  expect(sentTo(stubs, "POST", LIST)).toHaveLength(0);

  await dialog.getByRole("textbox", { name: "Name" }).fill(" forecaster ");
  await dialog.getByRole("combobox", { name: "Owner" }).selectOption({ label: "data-eng" });
  await dialog.getByRole("textbox", { name: "Purpose" }).fill("Forecasts demand");
  await dialog.getByRole("button", { name: "Create" }).click();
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
  await open(page, "/org/service-principals", { [`POST ${LIST}`]: refused(409, "KRISHIV_AGENT_NAME_TAKEN") });
  const dialog = await newAgent(page);
  await dialog.getByRole("textbox", { name: "Name" }).fill("loader");
  await dialog.getByRole("combobox", { name: "Owner" }).selectOption({ label: "Priya Shah" });
  await dialog.getByRole("textbox", { name: "Purpose" }).fill("Loads");
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(dialog.getByText("Another service account has this name. Choose another one.")).toBeVisible();
  await expect(dialog.getByRole("textbox", { name: "Purpose" })).toHaveValue("Loads");
});

test("a change sends the version read and only the purpose and the software", async ({ page }) => {
  const stubs = await open(page, PAGE);
  await page.getByRole("button", { name: "Change what it does" }).click();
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
  await page.getByRole("button", { name: "Change what it does" }).click();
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
  await page.getByRole("button", { name: "Change who answers for it" }).click();
  const form = page.getByRole("dialog", { name: "Change who answers for it" });
  await form.getByRole("combobox", { name: "Owner" }).selectOption({ label: "Priya Shah" });
  await form.getByRole("button", { name: "Change owner", exact: true }).click();
  await expect(form.getByText("Priya Shah already answers for this agent. Pick someone else.")).toBeVisible();
  expect(sentTo(stubs, "POST", `${LIST}/${SALES}:transfer`)).toHaveLength(0);
  const reads = sentTo(stubs, "GET", `${LIST}/${SALES}/credentials`).length;
  await form.getByRole("combobox", { name: "Owner" }).selectOption({ label: "data-eng" });
  await form.getByRole("button", { name: "Change owner", exact: true }).click();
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
  await page.getByRole("button", { name: "Suspend", exact: true }).click();
  await fitsEverywhere(page, dialog, { modal: true });
  await dialog.getByRole("button", { name: "Cancel" }).click();
  expect(sentTo(stubs, "POST", path)).toHaveLength(0);
  await page.getByRole("button", { name: "Suspend", exact: true }).click();
  await dialog.getByRole("button", { name: "Suspend" }).click();
  await expect(page.getByText("sales-helper is suspended.")).toBeVisible();
  expect(sentTo(stubs, "POST", path)[0]?.request.postDataJSON()).toEqual({});
});

test("an agent an admin suspended says who and why, and is resumed with one press", async ({ page }) => {
  const stubs = await open(page, `/org/agents/${TRIAGE}`);
  await expect(page.getByText(/^Suspended by an organization admin\./)).toBeVisible();
  await expect(page.getByText("Reason: Reads far more tables than it needs")).toBeVisible();
  await page.getByRole("button", { name: "Undo" }).click();
  await expect(page.getByText("ticket-triage works again.")).toBeVisible();
  expect(sentTo(stubs, "POST", `${LIST}/${TRIAGE}:resume`)).toHaveLength(1);
});

test("an agent nobody can answer for is not resumed, and the page says what to do first", async ({ page }) => {
  await open(page, `/org/agents/${TRIAGE}`, {
    [`POST ${LIST}/${TRIAGE}:resume`]: refused(409, "KRISHIV_AGENT_NO_OWNER"),
  });
  await page.getByRole("button", { name: "Undo" }).click();
  await expect(page.getByRole("alert")).toContainText("Change the owner first.");
  await expect(page.getByText(/^Suspended by an organization admin\./)).toBeVisible();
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
  await expect(page).toHaveURL("/org/service-principals");
  expect(sentTo(stubs, "DELETE", `${LIST}/${SALES}`).at(-1)?.request.headers()["if-match"]).toBe('"3"');
});

test("a new credential shows its secret once; after Done it is nowhere on the page", async ({ page }) => {
  const stubs = await open(page, PAGE);
  await page.getByRole("button", { name: "New credential" }).click();
  await page.getByRole("button", { name: "Create credential" }).click();
  await expect(page.getByText("The credential is created. Copy the secret now. It is shown only once.")).toBeVisible();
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
  await page.goto(PAGE);
  await stubs.settled();
  await page.getByRole("button", { name: "New credential" }).click();
  await page.getByRole("button", { name: "Create credential" }).click();
  await expect(page.getByRole("textbox", { name: "Client secret" })).toHaveValue(MADE_SECRET);
  overrides[`GET ${LIST}/${SALES}`] = { status: 400, json: ERROR("invalid") };
  await nextPoll(page);
  await expect(page.locator("main [role=alert]")).toHaveCount(1);
  await expect(page.getByRole("textbox", { name: "Client secret" })).toHaveValue(MADE_SECRET);
});

test("two credentials are as many as an agent has; deleting one makes room", async ({ page }) => {
  const overrides: Overrides = {};
  const stubs = await open(page, `/org/agents/${LOADER}`, overrides);
  const [first, second] = CREDENTIALS[LOADER] ?? [];
  await expect(
    page.getByText(
      "The agent has 2 live credentials already. Delete the one that is no longer used, then create the new one.",
    ),
  ).toBeVisible();
  await expect(page.getByRole("button", { name: "New credential" })).toHaveCount(0);
  await choose(page, first?.client_id ?? "", "Delete");
  overrides[`GET ${LIST}/${LOADER}/credentials`] = { json: { items: [second], next_page_token: null } };
  const dialog = page.getByRole("dialog", { name: "Delete this credential?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await dialog.getByRole("button", { name: "Delete" }).click();
  await expect(page.getByText(`The credential ${first?.client_id} is deleted.`)).toBeVisible();
  expect(sentTo(stubs, "DELETE", `${LIST}/${LOADER}/credentials/${first?.id}`)).toHaveLength(1);
  await expect(page.getByRole("button", { name: "New credential" })).toBeVisible();
});

test("an agent's access is linked only where the workspace has it as a member", async ({ page }) => {
  const acme = `/api/v1/w/${WORKSPACE.id}`;
  const agent = { id: SALES, kind: "agent", name: "sales-helper" };
  const members: { json: { items: object[] } } = { json: { items: [] } };
  const overrides: Overrides = {
    "GET /api/v1/org/workspaces": { json: { items: [WORKSPACE] } },
    [`GET ${acme}/role-bindings`]: {
      json: { items: [{ id: SALES, principal: agent, name: agent.name, roles: ["viewer"] }] },
    },
    [`GET ${acme}/members`]: members,
  };
  const stubs = await open(page, PAGE, overrides);
  const uses = page.getByRole("list", { name: "Can use" });
  await expect(uses).toContainText("See what it can use");
  await expect(uses.getByRole("link")).toHaveCount(0);

  members.json.items.push({ id: SALES, principal: agent, name: agent.name, added_at: NOW });
  await page.reload();
  await stubs.settled();
  await expect(uses.getByRole("link", { name: "See what it can use" })).toHaveAttribute(
    "href",
    `/w/acme/access/${SALES}`,
  );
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
