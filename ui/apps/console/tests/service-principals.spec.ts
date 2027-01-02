// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Service accounts: the list says how each signs in; New makes one, its role and its token, and goes on from where a
// step was refused; the page with its role, Rename and Delete on If-Match and a 412 said; its tokens, made with the
// secret shown once and removed after asking; another one's page never shows that secret; an unknown id; no access for
// a member who is not an admin.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { nextPoll, NOW, runningClock, SERVICE_PRINCIPALS, stubApi, WORKSPACE, WS_ROLES, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const LIST = "/api/v1/org/service-principals";
const CI = SERVICE_PRINCIPALS.items[0]!.id;
const PAGE = `/org/service-principals/${CI}`;
const SUPERSET = SERVICE_PRINCIPALS.items[2]!.id;

const MADE = { ...SERVICE_PRINCIPALS.items[2], id: "sp_01jde6x3rgf8xsrbaebxn7q3az", name: "finance", version: 1 };
const SECRET = "ksat_example_example_example";
const ACME = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";

/** Rename, in the page's menu. */
async function chooseRename(page: Page): Promise<void> {
  await page.getByRole("button", { name: /^More actions: (ci-|superset)/ }).click();
  await page.getByRole("menuitem", { name: "Rename", exact: true }).click();
}
/** From an account's page over the list to ci-deploy's. */
async function toCi(page: Page): Promise<void> {
  await page.getByRole("main").getByRole("link", { name: "Service accounts" }).first().click();
  await list(page).getByRole("link", { name: "ci-deploy" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("ci-deploy");
}
/** Makes a token named "release" and gives the box with its secret. */
async function makeToken(page: Page) {
  await page.getByRole("button", { name: "New token" }).click();
  await page.getByRole("textbox", { name: "Name" }).fill("release");
  await page.getByRole("dialog").getByRole("button", { name: "Create" }).click();
  const secret = page.getByRole("textbox", { name: "Token for ci-deploy" });
  await expect(secret).toHaveValue(SECRET);
  return secret;
}
const list = (page: Page) => page.getByRole("list", { name: "Service accounts" });
const signsIn = (page: Page) => page.getByRole("list", { name: "Signs in with" });

/** Delete, in the page's menu. */
async function chooseDelete(page: Page, name: string): Promise<void> {
  await page.getByRole("button", { name: `More actions: ${name}`, exact: true }).click();
  await page.getByRole("menuitem", { name: "Delete", exact: true }).click();
}

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

const sentTo = (stubs: Awaited<ReturnType<typeof open>>, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);

test("the list says how each one signs in, with the AI agents among them, by name", async ({ page }) => {
  await open(page, "/org/service-principals");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Service accounts");
  const rows = list(page).getByRole("listitem");
  await expect(rows).toHaveCount(6);
  await expect(rows.getByRole("link")).toHaveText([
    "ci-deploy",
    "legacy-export",
    "loader",
    "sales-helper",
    "superset",
    "ticket-triage",
  ]);
  await expect(rows.nth(0)).toContainText("2 tokens, GitHub Actions and 1 more");
  await expect(rows.nth(1)).toContainText("Suspended");
  await expect(rows.nth(2)).toContainText("AI agent, data-eng answers for it");
  await expect(rows.nth(5)).toContainText("AI agent, suspended");
  await expect(rows.nth(0).getByRole("link")).toHaveAttribute("href", PAGE);
  // The old address of the list of agents leads here.
  await page.goto("/org/agents");
  await expect(page).toHaveURL("/org/service-principals");
});

test("a longer list can be searched, and says when nothing matches", async ({ page }) => {
  const items = Array.from({ length: 12 }, (_, i) => ({ ...MADE, id: `sp_${i}`, name: `job-${i}` }));
  await open(page, "/org/service-principals", { [`GET ${LIST}`]: { json: { items } } });
  const search = page.getByRole("searchbox", { name: "Search service accounts" });
  await search.fill("JOB-11");
  await expect(list(page).getByRole("link")).toHaveText(["job-11"]);
  await search.fill("nobody");
  await expect(page.getByText("No service account matches")).toBeVisible();
});

test("New checks the name, makes the account, its role and its token, and opens it after the secret", async ({
  page,
}) => {
  const stubs = await open(page, "/org/service-principals", {
    "GET /api/v1/org/workspaces": { json: { items: [WORKSPACE] } },
    [`GET ${LIST}/${MADE.id}`]: { json: MADE },
    [`GET ${LIST}/${MADE.id}/tokens`]: { json: { items: [] } },
  });
  await page.getByRole("button", { name: "New" }).click();
  const dialog = page.getByRole("dialog", { name: "New service account" });
  const name = dialog.getByRole("textbox", { name: "Name" });
  await expect(name).toBeFocused();
  await fitsEverywhere(page, dialog, { modal: true });
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(dialog.getByText("Enter a name.")).toBeVisible();
  await expect(name).toBeFocused();
  expect(sentTo(stubs, "POST", LIST)).toHaveLength(0);
  await name.fill("  finance  ");
  await dialog.getByRole("radio", { name: "Viewer" }).check();
  await dialog.getByRole("button", { name: "Create" }).click();
  const secret = page.getByRole("textbox", { name: "Token for finance" });
  await expect(secret).toHaveValue(SECRET);
  const sent = sentTo(stubs, "POST", LIST);
  expect(sent.map((s) => s.request.postDataJSON())).toEqual([{ name: "finance" }]);
  expect(await sent[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
  expect(sentTo(stubs, "PUT", `${ACME}/role-bindings/${MADE.id}`).map((s) => s.request.postDataJSON())).toEqual([
    { roles: ["viewer"] },
  ]);
  expect(sentTo(stubs, "POST", `${LIST}/${MADE.id}/tokens`)[0]?.request.postDataJSON()).toMatchObject({
    name: "finance",
    scope: "read",
  });
  await page.getByRole("button", { name: "Done" }).click();
  await expect(page).toHaveURL(`/org/service-principals/${MADE.id}`);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("finance");
  await expect(secret).toHaveCount(0);
});

test("nothing is made while the workspaces are not read", async ({ page }) => {
  const overrides: Overrides = { "GET /api/v1/org/workspaces": { status: 500, json: ERROR("internal") } };
  const stubs = await open(page, "/org/service-principals", overrides);
  await page.getByRole("button", { name: "New" }).click();
  const dialog = page.getByRole("dialog", { name: "New service account" });
  await dialog.getByRole("textbox", { name: "Name" }).fill("finance");
  await expect(dialog.getByRole("alert")).toBeVisible();
  await expect(dialog.getByRole("button", { name: "Create" })).toBeDisabled();
  overrides["GET /api/v1/org/workspaces"] = { json: { items: [WORKSPACE] } };
  await dialog.getByRole("button", { name: "Try again" }).click();
  await expect(dialog.getByRole("radio", { name: "Viewer" })).toBeVisible();
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(page.getByRole("textbox", { name: "Token for finance" })).toHaveValue(SECRET);
  expect(sentTo(stubs, "PUT", `${ACME}/role-bindings/${MADE.id}`)).toHaveLength(1);
});

test("a role that is refused leaves the account made; the next try does not make another", async ({ page }) => {
  const role = `PUT ${ACME}/role-bindings/${MADE.id}`;
  const overrides: Overrides = {
    "GET /api/v1/org/workspaces": { json: { items: [WORKSPACE] } },
    [role]: { status: 500, json: ERROR("internal") },
  };
  const stubs = await open(page, "/org/service-principals", overrides);
  await page.getByRole("button", { name: "New" }).click();
  const dialog = page.getByRole("dialog", { name: "New service account" });
  await dialog.getByRole("textbox", { name: "Name" }).fill("finance");
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(dialog.getByRole("alert")).toContainText("finance is made, but has no role yet");
  delete overrides[role];
  await dialog.locator("form").getByRole("button", { name: "Try again" }).last().click();
  await expect(page.getByRole("textbox", { name: "Token for finance" })).toHaveValue(SECRET);
  expect(sentTo(stubs, "POST", LIST)).toHaveLength(1);
});

test("a name another has, in any case, is refused in the page's words and stays in the box", async ({ page }) => {
  await open(page, "/org/service-principals");
  await page.getByRole("button", { name: "New" }).click();
  const name = page.getByRole("textbox", { name: "Name" });
  await name.fill("Superset");
  await page.getByRole("dialog").getByRole("button", { name: "Create" }).click();
  await expect(page.getByText("Another service account has this name. Choose another one.")).toBeVisible();
  await expect(name).toHaveValue("Superset");
  await expect(name).toBeFocused();
});

test("none yet is said; a member who is not an admin is told who sees them", async ({ page }) => {
  const overrides: Overrides = {
    [`GET ${LIST}`]: { json: { items: [] } },
    "GET /api/v1/org/agents": { json: { items: [] } },
  };
  await open(page, "/org/service-principals", overrides);
  await expect(page.getByText("No service accounts yet")).toBeVisible();
  overrides[`GET ${LIST}`] = { status: 403, json: ERROR("forbidden") };
  overrides[`GET ${LIST}/${CI}`] = { status: 403, json: ERROR("forbidden") };
  await page.reload();
  await expect(page.getByText("Only an organization admin can see service accounts")).toBeVisible();
  await expect(page.getByRole("button", { name: "New" })).toHaveCount(0);
  await page.goto(PAGE);
  await expect(page.getByText("Only organization admins see service accounts")).toBeVisible();
});

test("agents that do not load are said, and the other accounts stay", async ({ page }) => {
  await open(page, "/org/service-principals", { "GET /api/v1/org/agents": { status: 400, json: ERROR("invalid") } });
  await expect(page.getByRole("alert")).toContainText("AI agents did not load");
  await expect(list(page).getByRole("link")).toHaveText(["ci-deploy", "legacy-export", "superset"]);
});

test("an unknown id is said, with the way back", async ({ page }) => {
  await open(page, "/org/service-principals/sp_gone");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("This service account does not exist");
  await expect(page.getByRole("link", { name: "See all service accounts" })).toHaveAttribute(
    "href",
    "/org/service-principals",
  );
});

test("Rename sends the name with If-Match and says it is done", async ({ page }) => {
  const stubs = await open(page, PAGE);
  await chooseRename(page);
  const name = page.getByRole("textbox", { name: "New name" });
  await name.fill("SUPERSET");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toHaveText(
    "There is already a service account named SUPERSET. Pick another name.",
  );
  await name.fill("ci-release");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText("Renamed to ci-release.")).toBeVisible();
  const sent = sentTo(stubs, "PATCH", `${LIST}/${CI}`).at(-1);
  expect(sent?.request.postDataJSON()).toEqual({ name: "ci-release" });
  expect(sent?.request.headers()["if-match"]).toBe('"3"');
});

test("a rename or a delete of one changed since it was read says so", async ({ page }) => {
  await open(page, PAGE, {
    [`PATCH ${LIST}/${CI}`]: { status: 412, json: ERROR("precondition_failed") },
    [`DELETE ${LIST}/${CI}`]: { status: 412, json: ERROR("precondition_failed") },
  });
  await chooseRename(page);
  await page.getByRole("textbox", { name: "New name" }).fill("ci-release");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toContainText("Someone else changed ci-deploy while you were renaming it.");
  await expect(page.getByRole("textbox", { name: "New name" })).toHaveValue("ci-release");
  await page.getByRole("button", { name: "Cancel" }).click();
  await chooseDelete(page, "ci-deploy");
  await fitsEverywhere(page, page.getByRole("dialog"), { modal: true });
  await page.getByRole("dialog").getByRole("button", { name: "Delete" }).click();
  await expect(page.getByRole("alert")).toContainText("Someone else changed ci-deploy since you opened it.");
});

test("after a stale rename the next save sends the version read again, with the typed name", async ({ page }) => {
  const key = `PATCH ${LIST}/${CI}`;
  const overrides: Overrides = { [key]: { status: 412, json: ERROR("precondition_failed") } };
  const stubs = await open(page, PAGE, overrides);
  await chooseRename(page);
  await page.getByRole("textbox", { name: "New name" }).fill("ci-release");
  overrides[`GET ${LIST}/${CI}`] = { json: { ...SERVICE_PRINCIPALS.items[0], version: 9 } };
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toContainText("Someone else changed ci-deploy");
  delete overrides[key];
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText("Renamed to ci-release.")).toBeVisible();
  const sent = sentTo(stubs, "PATCH", `${LIST}/${CI}`);
  expect(sent.map((x) => x.request.headers()["if-match"])).toEqual(['"3"', '"9"']);
});

test("a rename sends the version read when the form opened, though a background read moved it since", async ({
  page,
}) => {
  const key = `PATCH ${LIST}/${CI}`;
  const overrides: Overrides = {};
  await runningClock(page);
  const stubs = await stubApi(page, overrides);
  await page.goto(PAGE);
  await stubs.settled();
  await chooseRename(page);
  await page.getByRole("textbox", { name: "New name" }).fill("ci-release");
  // Another admin renames it: the next poll reads it again at version 9 under the open form.
  overrides[`GET ${LIST}/${CI}`] = { json: { ...SERVICE_PRINCIPALS.items[0], name: "ci-prod", version: 9 } };
  overrides[key] = { status: 412, json: ERROR("precondition_failed") };
  await nextPoll(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("ci-prod");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toContainText("Someone else changed ci-prod");
  await expect(page.getByRole("textbox", { name: "New name" })).toHaveValue("ci-release");
  expect(sentTo(stubs, "PATCH", `${LIST}/${CI}`).map((x) => x.request.headers()["if-match"])).toEqual(['"3"']);
});

test("a delete that ends after its page was left removes that one and stays on the page now open", async ({ page }) => {
  const stubs = await open(page, `/org/service-principals/${SUPERSET}`);
  let release = () => {};
  const held = new Promise<void>((r) => (release = r));
  await page.route(`**${LIST}/${CI}`, async (route) => {
    if (route.request().method() !== "DELETE") return route.fallback();
    await held;
    await route.fallback();
  });
  await toCi(page);
  await chooseDelete(page, "ci-deploy");
  const deleting = page.waitForRequest((r) => r.method() === "DELETE");
  await page.getByRole("dialog").getByRole("button", { name: "Delete" }).click();
  await deleting;
  await page.evaluate(() => history.go(-2));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("superset");
  const reads = sentTo(stubs, "GET", `${LIST}/${CI}`).length;
  const lists = sentTo(stubs, "GET", LIST).length;
  release();
  await expect.poll(() => sentTo(stubs, "DELETE", `${LIST}/${CI}`).length).toBe(1);
  await stubs.settled();
  await expect(page).toHaveURL(`/org/service-principals/${SUPERSET}`);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("superset");
  // The deleted one's page and the list are read again when next shown, not taken from the cache.
  await page.getByRole("main").getByRole("link", { name: "Service accounts" }).first().click();
  await expect.poll(() => sentTo(stubs, "GET", LIST).length).toBe(lists + 1);
  await list(page).getByRole("link", { name: "ci-deploy" }).click();
  await expect.poll(() => sentTo(stubs, "GET", `${LIST}/${CI}`).length).toBe(reads + 1);
});

test("Delete asks once, naming it and what goes with it, then returns to the list", async ({ page }) => {
  const stubs = await open(page, PAGE);
  await chooseDelete(page, "ci-deploy");
  const dialog = page.getByRole("dialog", { name: "Delete the service account ci-deploy?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("Its tokens stop working at once, and its role and access go with it.");
  expect(sentTo(stubs, "DELETE", `${LIST}/${CI}`)).toHaveLength(0);
  await dialog.getByRole("button", { name: "Delete" }).click();
  await expect(page).toHaveURL("/org/service-principals");
  const sent = sentTo(stubs, "DELETE", `${LIST}/${CI}`);
  expect(sent).toHaveLength(1);
  expect(sent[0]?.request.headers()["if-match"]).toBe('"3"');
});

test("Suspend asks once, then says so, and its tokens are read again", async ({ page }) => {
  const one = SERVICE_PRINCIPALS.items[0]!;
  const suspended = { ...one, deactivated: true, version: one.version + 1 };
  const stubs = await open(page, PAGE, {
    [`GET ${LIST}/${CI}`]: [{ json: one }, { json: suspended }],
    [`POST ${LIST}/${CI}:deactivate`]: { json: suspended },
  });
  await expect(page.getByRole("button", { name: "Undo" })).toHaveCount(0);
  await page.getByRole("button", { name: "Suspend" }).click();
  const dialog = page.getByRole("dialog", { name: "Suspend the service account ci-deploy?" });
  await expect(dialog).toContainText("Its tokens are deleted and what uses them stops. Its role and access are kept.");
  await fitsEverywhere(page, dialog, { modal: true });
  const post = `${LIST}/${CI}:deactivate`;
  expect(sentTo(stubs, "POST", post)).toHaveLength(0);
  const reads = sentTo(stubs, "GET", `${LIST}/${CI}/tokens`).length;
  await dialog.getByRole("button", { name: "Suspend" }).click();
  await expect(dialog).toBeHidden();
  await expect(page.getByText("ci-deploy is suspended. Its tokens are deleted.")).toBeVisible();
  await expect(page.getByText("It cannot sign in and its jobs do not run")).toBeVisible();
  await fitsEverywhere(page, page.getByRole("main"));
  await expect(page.getByRole("button", { name: "Undo" })).toBeVisible();
  const sent = sentTo(stubs, "POST", post);
  expect(sent).toHaveLength(1);
  expect(await sent[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
  await expect.poll(() => sentTo(stubs, "GET", `${LIST}/${CI}/tokens`).length).toBeGreaterThan(reads);
});

test("Undo asks nothing and says a new token is needed", async ({ page }) => {
  const one = SERVICE_PRINCIPALS.items[0]!;
  const stubs = await open(page, PAGE, {
    [`GET ${LIST}/${CI}`]: [{ json: { ...one, deactivated: true } }, { json: one }],
  });
  await page.getByRole("button", { name: "Undo" }).click();
  await expect(page.getByText("ci-deploy works again. Give it a new token.")).toBeVisible();
  await expect(page.getByRole("button", { name: "Suspend" })).toBeVisible();
  expect(sentTo(stubs, "POST", `${LIST}/${CI}:reactivate`)).toHaveLength(1);
});

test("a refused suspend is said and leaves it active", async ({ page }) => {
  await open(page, PAGE, { [`POST ${LIST}/${CI}:deactivate`]: { status: 403, json: ERROR("forbidden") } });
  await page.getByRole("button", { name: "Suspend" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Suspend" }).click();
  await expect(page.getByRole("alert")).toContainText("ci-deploy was not suspended");
  await expect(page.getByRole("dialog")).toBeHidden();
  await expect(page.getByRole("button", { name: "Suspend" })).toBeVisible();
});

test("its role stands first, with where it has it, and can be changed", async ({ page }) => {
  const binding = {
    id: CI,
    principal: { id: CI, kind: "service_principal", name: "ci-deploy" },
    name: "ci-deploy",
    roles: ["operator"],
  };
  const stubs = await open(page, PAGE, {
    "GET /api/v1/org/workspaces": { json: { items: [WORKSPACE] } },
    [`GET ${ACME}/role-bindings`]: { json: { items: [...WS_ROLES.items, binding] } },
  });
  const role = page.getByRole("list", { name: "Role of the service account" });
  await expect(role.getByRole("listitem")).toHaveCount(1);
  await expect(role).toContainText("Operator: adds data and runs jobs");
  await role.getByRole("button", { name: "Change the role" }).click();
  const dialog = page.getByRole("dialog");
  await fitsEverywhere(page, dialog, { modal: true });
  await dialog.getByRole("radio", { name: "Viewer" }).check();
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText("ci-deploy has a new role: Viewer.")).toBeVisible();
  expect(sentTo(stubs, "PUT", `${ACME}/role-bindings/${CI}`)[0]?.request.postDataJSON()).toEqual({ roles: ["viewer"] });
});

test("an account without a role says so", async ({ page }) => {
  await open(page, `/org/service-principals/${SUPERSET}`, {
    "GET /api/v1/org/workspaces": { json: { items: [WORKSPACE] } },
  });
  await expect(page.getByRole("list", { name: "Role of the service account" })).toContainText("No role yet");
});

test("an account that is in a workspace only through a team can use what the team can", async ({ page }) => {
  const superset = { id: SUPERSET, kind: "service_principal", name: "superset" };
  const team = { id: "team_01jde6x3rgf8xsrbaebxn7q36b", kind: "team", name: "data-eng" };
  await open(page, `/org/service-principals/${SUPERSET}`, {
    "GET /api/v1/org/workspaces": { json: { items: [WORKSPACE] } },
    [`GET ${ACME}/members`]: {
      json: { items: [{ id: SUPERSET, principal: superset, name: "superset", added_at: NOW, through: [team] }] },
    },
  });
  await expect(page.getByRole("list", { name: "Role of the service account" })).toContainText("No role yet");
  const uses = page.getByRole("list", { name: "Can use" });
  await expect(uses.getByRole("link", { name: "See what it can use" })).toHaveAttribute(
    "href",
    `/w/acme/access/${SUPERSET}`,
  );
  await expect(uses).not.toContainText("Nothing yet");
});

test("what an account can use that does not load is said, not shown as nothing", async ({ page }) => {
  await open(page, `/org/service-principals/${SUPERSET}`, {
    "GET /api/v1/org/workspaces": { json: { items: [WORKSPACE] } },
    [`GET ${ACME}/members`]: { status: 403, json: ERROR("forbidden") },
  });
  const uses = page.getByRole("region", { name: "Can use" });
  await expect(uses.getByRole("alert")).toBeVisible();
  await expect(uses.getByRole("button", { name: "Try again" })).toBeVisible();
  await expect(uses.getByRole("list")).toHaveCount(0);
  await expect(uses).not.toContainText("Nothing yet");
  await expect(page.getByRole("list", { name: "Role of the service account" })).toContainText("No role yet");
});

test("when a later read of what an account can use fails, that is said and nothing is given from the earlier list", async ({
  page,
}) => {
  const overrides: Overrides = { "GET /api/v1/org/workspaces": { json: { items: [WORKSPACE] } } };
  await runningClock(page);
  const stubs = await stubApi(page, overrides);
  await page.goto(PAGE);
  await stubs.settled();
  const uses = page.getByRole("region", { name: "Can use" });
  const link = uses.getByRole("link", { name: "See what it can use" });
  const give = uses.getByRole("button", { name: "Give access" });
  await expect(link).toBeVisible();
  await expect(give).toBeVisible();
  overrides[`GET ${ACME}/members`] = { status: 403, json: ERROR("forbidden") };
  await nextPoll(page);
  await expect(uses.getByRole("alert")).toBeVisible();
  await expect(give).toHaveCount(0);
  await expect(link).toHaveCount(0);
  delete overrides[`GET ${ACME}/members`];
  await uses.getByRole("button", { name: "Try again" }).click();
  await expect(link).toBeVisible();
  await expect(give).toBeVisible();
  await expect(uses.getByRole("alert")).toHaveCount(0);
});

test("an open Give access keeps its workspaces when a later read fails, and gives where it says", async ({ page }) => {
  const SAMPLES = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37b";
  const samples = { ...WORKSPACE, id: "ws_01jde6x3rgf8xsrbaebxn7q37b", name: "samples" };
  const ci = { id: CI, kind: "service_principal", name: "ci-deploy" };
  const members = { json: { items: [{ id: CI, principal: ci, name: "ci-deploy", added_at: NOW }] } };
  const found = (id: string, kind: string, full_name: string) => ({ json: { items: [{ id, kind, full_name }] } });
  const opens = { grantee: ci, verb: "USE", kind: "", source: "direct", expires_at: null };
  let given = false;
  const overrides: Overrides = {
    "GET /api/v1/org/workspaces": { json: { items: [WORKSPACE, samples] } },
    [`GET ${SAMPLES}/members`]: members,
    [`GET ${SAMPLES}/role-bindings`]: { json: { items: [] } },
    [`GET ${SAMPLES}/search`]: found("tbl_trades", "table", "main.market.trades"),
    [`GET ${SAMPLES}/lookup?name=main.market&kind=schema`]: found("sch_market", "schema", "main.market"),
    [`GET ${SAMPLES}/lookup?name=main`]: found("cat_main", "catalog", "main"),
    // As the server: what was given is in the very next answer.
    [`GET ${SAMPLES}/grants`]: { json: () => ({ items: given ? [opens] : [] }) },
    [`POST ${SAMPLES}/grants`]: {
      status: 201,
      json: () => {
        given = true;
        return {};
      },
    },
    [`POST ${SAMPLES}/access:explain`]: { json: { allowed: true, chain: [] } },
  };
  await runningClock(page);
  const stubs = await stubApi(page, overrides);
  await page.goto(PAGE);
  await stubs.settled();
  const uses = page.getByRole("region", { name: "Can use" });
  const give = uses.getByRole("button", { name: "Give access" });
  const dialog = page.getByRole("dialog", { name: "Give access" });
  const where = dialog.getByRole("combobox", { name: "Workspace" });
  const gets = dialog.getByRole("list", { name: "What they get" }).getByRole("listitem");
  const choose = async () => {
    await give.click();
    await where.selectOption("samples");
    await dialog.getByRole("combobox", { name: "Data" }).fill("trades");
    await dialog.getByRole("option", { name: /^main\.market\.trades/ }).click();
  };
  await choose();
  await expect(gets).toHaveCount(2);
  overrides[`GET ${SAMPLES}/members`] = { status: 403, json: ERROR("forbidden") };
  await nextPoll(page);
  // The window makes the page behind it inert, so its alert has no role there.
  await expect(page.locator("main [role=alert]")).toHaveCount(1);
  await expect(where.locator("option")).toHaveText(["acme", "samples"]);
  await expect(where).toHaveValue(samples.id);
  await dialog.getByRole("button", { name: "Give access" }).click();
  await expect(dialog).toHaveCount(0);
  expect(sentTo(stubs, "POST", `${ACME}/grants`)).toHaveLength(0);
  expect(sentTo(stubs, "POST", `${SAMPLES}/grants`).map((s) => s.request.postDataJSON().object)).toEqual([
    "table/tbl_trades",
    "catalog/cat_main",
    "schema/sch_market",
  ]);
  overrides[`GET ${SAMPLES}/members`] = members;
  await expect(give).toHaveCount(0);
  await uses.getByRole("button", { name: "Try again" }).click();
  await choose();
  // What it can open was read again: opening what holds the data is no longer part of what it gets.
  await expect(gets).toHaveCount(1);
});

for (const change of ["is taken out of its team", "loses its team, which is deleted"] as const)
  test(`an account that ${change} no longer shows what the team could use`, async ({ page }) => {
    const superset = { id: SUPERSET, kind: "service_principal", name: "superset" };
    const member = { id: SUPERSET, principal: superset, name: "superset", added_at: NOW };
    const team = { id: "team_01jde6x3rgf8xsrbaebxn7q36b", kind: "team", name: "data-eng" };
    const overrides: Overrides = {
      "GET /api/v1/org/workspaces": { json: { items: [WORKSPACE] } },
      [`GET ${ACME}/members`]: { json: { items: [{ ...member, through: [team] }] } },
      [`GET /api/v1/org/teams/${team.id}/members`]: { json: { items: [member] } },
    };
    await open(page, `/org/service-principals/${SUPERSET}`, overrides);
    const uses = page.getByRole("list", { name: "Can use" });
    const openSettings = async (row: string) => {
      await page.getByRole("link", { name: "Settings", exact: true }).click();
      await page.getByRole("main").getByRole("link", { name: row, exact: true }).click();
    };
    await expect(uses.getByRole("link", { name: "See what it can use" })).toBeVisible();
    await openSettings("People");
    await page.getByRole("main").getByRole("link", { name: "Teams", exact: true }).click();
    await page.getByRole("main").getByRole("link", { name: "data-eng" }).click();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("data-eng");
    overrides[`GET ${ACME}/members`] = { json: { items: [] } };
    if (change === "is taken out of its team") {
      await page.getByRole("button", { name: "Remove superset from data-eng" }).click();
      await page.getByRole("dialog").getByRole("button", { name: "Remove" }).click();
      await expect(page.getByRole("status")).toHaveText("Removed superset from data-eng.");
    } else {
      await chooseDelete(page, "data-eng");
      await page.getByRole("dialog").getByRole("button", { name: "Delete" }).click();
      await expect(page).toHaveURL("/org/teams");
    }
    // In the page, not loaded anew: what was read before is still held.
    await openSettings("Service accounts");
    await list(page).getByRole("link", { name: "superset" }).click();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("superset");
    await expect(uses).toContainText("Nothing yet");
  });

for (const where of ["the list", "its own page"] as const)
  test(`an account removed from a workspace on ${where} of Access no longer shows what it could use`, async ({
    page,
  }) => {
    const superset = { id: SUPERSET, kind: "service_principal", name: "superset" };
    const member = { id: SUPERSET, principal: superset, name: "superset", added_at: NOW };
    const overrides: Overrides = {
      "GET /api/v1/org/workspaces": { json: { items: [WORKSPACE] } },
      [`GET ${ACME}/members`]: { json: { items: [member] } },
      [`DELETE ${ACME}/members/${SUPERSET}`]: { status: 204 },
    };
    await open(page, `/org/service-principals/${SUPERSET}`, overrides);
    const uses = page.getByRole("list", { name: "Can use" });
    await uses.getByRole("link", { name: "See what it can use" }).click();
    await expect(page).toHaveURL(new RegExp(`/w/acme/access/${SUPERSET}`));
    if (where === "the list") await page.getByRole("main").getByRole("link", { name: "Access", exact: true }).click();
    await page.getByRole("button", { name: "More actions: superset" }).click();
    await page.getByRole("menuitem", { name: "Remove from this workspace" }).click();
    overrides[`GET ${ACME}/members`] = { json: { items: [] } };
    await page.getByRole("dialog").getByRole("button", { name: "Remove" }).click();
    await expect(page.getByRole("button", { name: "More actions: superset" })).toHaveCount(0);
    // In the page, not loaded anew: what was read before is still held.
    await page.getByRole("link", { name: "Settings", exact: true }).click();
    await page.getByRole("main").getByRole("link", { name: "Service accounts", exact: true }).click();
    await list(page).getByRole("link", { name: "superset" }).click();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("superset");
    await expect(uses).toContainText("Nothing yet");
  });

test("its tokens are listed with when they end and when they were used", async ({ page }) => {
  await open(page, PAGE);
  await expect(page.getByRole("main")).toContainText("Last used");
  const first = signsIn(page).getByRole("listitem").filter({ hasText: "Token github-actions" });
  await expect(first).toContainText("Works until");
  await expect(first).toContainText("reads and runs jobs");
  await expect(first).toContainText("last used");
  await expect(signsIn(page).getByRole("listitem")).toHaveCount(5);
  await fitsEverywhere(page, page.getByRole("main"));
});

test("New token is made for this one with an Idempotency-Key; its secret is shown once, here only", async ({
  page,
}) => {
  const stubs = await open(page, PAGE);
  await page.getByRole("button", { name: "New token" }).click();
  const dialog = page.getByRole("dialog", { name: "Token for ci-deploy" });
  await expect(dialog.getByRole("textbox", { name: "Name" })).toBeFocused();
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog.getByLabel("Works in").getByRole("option").first()).toHaveText("Everywhere it has a role");
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(dialog.getByText("Enter a name")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog")).toHaveCount(0);
  const secret = await makeToken(page);
  const sent = sentTo(stubs, "POST", `${LIST}/${CI}/tokens`);
  expect(sent.map((s) => s.request.postDataJSON())).toEqual([
    { name: "release", scope: "read", expires_at: new Date(Date.parse(NOW) + 90 * 86_400_000).toISOString() },
  ]);
  expect(await sent[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
  // The list is read again, and the person's own tokens are not touched.
  await expect.poll(() => sentTo(stubs, "GET", `${LIST}/${CI}/tokens`).length).toBe(2);
  expect(stubs.sent.some((s) => s.path === "/api/v1/me/tokens")).toBe(false);
  // Closed, it is nowhere: not here, and not in what the browser keeps.
  await page.getByRole("button", { name: "Done" }).click();
  await expect(secret).toHaveCount(0);
  const kept = await page.evaluate(() => JSON.stringify([{ ...localStorage }, { ...sessionStorage }, history.state]));
  expect(kept).not.toContain(SECRET);
});

test("Replace makes a token that can do the same, and the old one stays until it is removed", async ({ page }) => {
  const stubs = await open(page, PAGE);
  await page.getByRole("button", { name: "Replace the token github-actions" }).click();
  const dialog = page.getByRole("dialog", { name: "Replace the token github-actions" });
  await expect(dialog).toContainText("The old one keeps working until you remove it.");
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(page.getByRole("textbox", { name: "Token for ci-deploy" })).toHaveValue(SECRET);
  await expect(page.getByText("The old token still works.")).toBeVisible();
  expect(sentTo(stubs, "POST", `${LIST}/${CI}/tokens`)[0]?.request.postDataJSON()).toMatchObject({
    name: "github-actions",
    scope: "run",
    workspaces: ["ws_01jde6x3rgf8xsrbaebxn7q37a"],
  });
  expect(stubs.sent.filter((s) => s.method === "DELETE")).toEqual([]);
});

test("a secret in its window outlives a later read of the service account that fails", async ({ page }) => {
  const overrides: Overrides = {};
  await runningClock(page);
  const stubs = await stubApi(page, overrides);
  await page.goto(PAGE);
  await stubs.settled();
  const secret = await makeToken(page);
  overrides[`GET ${LIST}/${CI}`] = { status: 400, json: ERROR("invalid") };
  await nextPoll(page);
  await expect(page.locator("main [role=alert]")).toHaveCount(1);
  await expect(secret).toHaveValue(SECRET);
});

test("Back while a question is open closes it, and the page before can be used", async ({ page }) => {
  await open(page, `/org/service-principals/${SUPERSET}`);
  await toCi(page);
  await page.getByRole("button", { name: "More actions: github-actions" }).click();
  await page.getByRole("menuitem", { name: "Remove", exact: true }).click();
  await expect(page.getByRole("dialog")).toBeVisible();
  await page.goBack();
  await expect(page).toHaveURL("/org/service-principals");
  await expect(page.locator("dialog[open]")).toHaveCount(0);
  await list(page).getByRole("link", { name: "superset" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("superset");
});

test("a page that goes to another service account shows nothing a rename or a delete of the first answered", async ({
  page,
}) => {
  await open(page, `/org/service-principals/${SUPERSET}`, {
    [`DELETE ${LIST}/${CI}`]: { status: 412, json: ERROR("precondition_failed") },
  });
  await toCi(page);
  await chooseRename(page);
  await page.getByRole("textbox", { name: "New name" }).fill("ci-release");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText("Renamed to ci-release.")).toBeVisible();
  await page.getByRole("button", { name: /^More actions: ci-/ }).click();
  await page.getByRole("menuitem", { name: "Delete", exact: true }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Delete" }).click();
  await expect(page.getByRole("alert")).toContainText("since you opened it");
  // Straight to the other's page, which is cached: the same page instance, without the list between.
  await page.evaluate(() => history.go(-2));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("superset");
  await expect(page.getByRole("alert")).toHaveCount(0);
  await expect(page.getByText("Renamed to ci-release.")).toHaveCount(0);
});

test("a page that goes from one service account to another shows no secret of the first", async ({ page }) => {
  await open(page, `/org/service-principals/${SUPERSET}`);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("superset");
  await toCi(page);
  const secret = await makeToken(page);
  // Straight to the other's page, which is cached: the same page instance, without the list between.
  await page.evaluate(() => history.go(-2));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("superset");
  await expect(secret).toHaveCount(0);
});

/** Picks Remove in a token's "…" menu. */
async function askRemove(page: Page, token: string) {
  await page.getByRole("button", { name: `More actions: ${token}` }).click();
  await page.getByRole("menuitem", { name: "Remove", exact: true }).click();
}

test("Remove asks once, naming the token, then sends the DELETE; a refusal is said", async ({ page }) => {
  const stubs = await open(page, PAGE, {
    [`DELETE ${LIST}/${CI}/tokens/tok_01jde6x3rgf8xsrbaebxn7q3bb`]: { status: 500, json: ERROR("internal") },
  });
  await askRemove(page, "github-actions");
  const dialog = page.getByRole("dialog", { name: "Remove the token github-actions?" });
  await fitsEverywhere(page, dialog, { modal: true });
  const path = `${LIST}/${CI}/tokens/tok_01jde6x3rgf8xsrbaebxn7q3bc`;
  expect(sentTo(stubs, "DELETE", path)).toHaveLength(0);
  await dialog.getByRole("button", { name: "Remove" }).click();
  await expect.poll(() => sentTo(stubs, "DELETE", path).length).toBe(1);
  await expect(dialog).toBeHidden();
  await askRemove(page, "staging");
  await page.getByRole("dialog").getByRole("button", { name: "Remove" }).click();
  await expect(page.getByRole("alert")).toContainText("The token was not removed");
});

test("a team's service account links to its page", async ({ page }) => {
  await open(page, "/org/teams/team_01jde6x3rgf8xsrbaebxn7q36b");
  await expect(page.getByRole("link", { name: "ci-deploy" })).toHaveAttribute("href", PAGE);
});

test("a rename that answers after its form was closed and opened again leaves the new form open", async ({ page }) => {
  const stubs = await open(page, `/org/service-principals/${SUPERSET}`);
  let release = () => {};
  const held = new Promise<void>((r) => (release = r));
  await page.route(`**${LIST}/${CI}`, async (route) => {
    if (route.request().method() !== "PATCH") return route.fallback();
    await held;
    await route.fallback();
  });
  await toCi(page);
  await chooseRename(page);
  await page.getByRole("textbox", { name: "New name" }).fill("ci-release");
  const renaming = page.waitForRequest((r) => r.method() === "PATCH");
  await page.getByRole("button", { name: "Save" }).click();
  await renaming;
  // To the other one's page and back (the same page instance), then Rename again.
  await page.evaluate(() => history.go(-2));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("superset");
  await page.evaluate(() => history.go(2));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("ci-deploy");
  await chooseRename(page);
  const name = page.getByRole("textbox", { name: "New name" });
  await name.fill("ci-main");
  release();
  await expect.poll(() => sentTo(stubs, "PATCH", `${LIST}/${CI}`).length).toBe(1);
  await stubs.settled();
  await expect(page.getByText("Renamed to ci-release.")).toBeVisible();
  await expect(name).toHaveValue("ci-main");
  // The reopened form saves on top of the first save's answer (version 4), not of the read before it.
  await page.getByRole("button", { name: "Save" }).click();
  await expect.poll(() => sentTo(stubs, "PATCH", `${LIST}/${CI}`).length).toBe(2);
  expect(sentTo(stubs, "PATCH", `${LIST}/${CI}`)[1]?.request.headers()["if-match"]).toBe('"4"');
});
