// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Teams : the list with who is in each, and a search once it is long; New team opens
// the team made, a name another team has is refused in the page's words; the team page with its members (a person
// linked, their state, a service principal), Add people from those not yet in it, Remove and Delete asking first,
// Rename and Delete with If-Match and a 412 said; its role and access given from its page; an unknown id; no access for a
// member who is not an admin.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { ALL_WORKSPACES, nextPoll, NOW, PEOPLE, runningClock, stubApi, TEAMS, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const DATA_ENG = TEAMS.items[1];
const ON_CALL = TEAMS.items[2];
const WORKSPACE_ID = "ws_01jde6x3rgf8xsrbaebxn7q37a";
const PRIYA = PEOPLE.items[3];

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

const sentTo = (stubs: Awaited<ReturnType<typeof open>>, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);

/** Picks an item of the team's menu. */
async function choose(page: Page, team: string, item: string) {
  await page.getByRole("button", { name: `More actions: ${team}` }).click();
  await page.getByRole("menuitem", { name: item }).click();
}

const teamRows = (page: Page) => page.getByRole("list", { name: "Teams", exact: true }).getByRole("listitem");

test("the list shows who is in each team, by name", async ({ page }) => {
  await open(page, "/org/teams");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("People");
  await expect(page.getByRole("link", { name: "Teams", exact: true })).toHaveAttribute("aria-current", "page");
  await expect(teamRows(page)).toHaveText([
    /analytics\s*Meera Kapoor, Priya Shah\s*2 people/,
    /data-eng\s*Lena Fischer, Priya Shah\s*3 members/,
    /on-call\s*Nobody yet\s*$/,
    /platform\s*Asha Rao/,
  ]);
  await expect(page.getByRole("link", { name: "data-eng" })).toHaveAttribute("href", `/org/teams/${DATA_ENG?.id}`);
  await expect(page.getByRole("searchbox", { name: "Find a team" })).toHaveCount(0);
});

test("a member added elsewhere moves the team's member count while the list is open", async ({ page }) => {
  const overrides: Overrides = {};
  await runningClock(page);
  const stubs = await stubApi(page, overrides);
  await page.goto("/org/teams");
  await stubs.settled();
  const analytics = teamRows(page).nth(0);
  await expect(analytics).toContainText("2 people");
  overrides["GET /api/v1/org/teams"] = {
    json: { ...TEAMS, items: TEAMS.items.map((t) => (t.name === "analytics" ? { ...t, member_count: 3 } : t)) },
  };
  await nextPoll(page);
  await expect(analytics).toContainText("3 members");
});

test("a long list has a search that keeps the teams whose name holds the text, and says when none does", async ({
  page,
}) => {
  const more = Array.from({ length: 8 }, (_, i) => ({ ...ON_CALL, id: `team_more${i}`, name: `shift-${i}` }));
  await open(page, "/org/teams", {
    "GET /api/v1/org/teams": { json: { ...TEAMS, items: [...TEAMS.items, ...more] } },
  });
  await expect(teamRows(page)).toHaveCount(12);
  const search = page.getByRole("searchbox", { name: "Find a team" });
  await search.fill("DATA");
  await expect(teamRows(page).getByRole("link")).toHaveText(["data-eng"]);
  await search.fill("nobody");
  await expect(page.getByText("No team matches")).toBeVisible();
});

test("New team checks the name, sends it once with an Idempotency-Key and opens the team made", async ({ page }) => {
  const stubs = await open(page, "/org/teams");
  await page.getByRole("button", { name: "New team" }).click();
  const name = page.getByRole("textbox", { name: "Name" });
  await expect(name).toBeFocused();
  await page.getByRole("button", { name: "Create team" }).click();
  await expect(page.getByText("Enter a name for the team.")).toBeVisible();
  await expect(name).toBeFocused();
  await name.fill("  finance  ");
  await page.getByRole("button", { name: "Create team" }).click();
  await expect(page).toHaveURL("/org/teams/team_01jde6x3rgf8xsrbaebxn7q36z");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("finance");
  const sent = sentTo(stubs, "POST", "/api/v1/org/teams");
  expect(sent.map((s) => s.request.postDataJSON())).toEqual([{ name: "finance" }]);
  expect(await sent[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
});

test("a name another team has, in any case, is refused in the page's words and stays in the box", async ({ page }) => {
  await open(page, "/org/teams");
  await page.getByRole("button", { name: "New team" }).click();
  await page.getByRole("textbox", { name: "Name" }).fill("Analytics");
  await page.getByRole("button", { name: "Create team" }).click();
  await expect(page.getByRole("alert")).toHaveText("There is already a team named Analytics. Pick another name.");
  await expect(page.getByRole("textbox", { name: "Name" })).toHaveValue("Analytics");
  await expect(page).toHaveURL("/org/teams");
});

test("no teams yet is said", async ({ page }) => {
  await open(page, "/org/teams", { "GET /api/v1/org/teams": { json: { items: [] } } });
  await expect(page.getByText("No teams yet")).toBeVisible();
});

test("a member who is not an admin is told who manages teams, with no New team", async ({ page }) => {
  await open(page, "/org/teams", { "GET /api/v1/org/teams": { status: 403, json: ERROR("forbidden") } });
  await expect(page.getByText("Only an organization admin sees the teams")).toBeVisible();
  await expect(page.getByRole("button", { name: "New team" })).toHaveCount(0);
});

const memberRows = (page: Page) => page.getByRole("list", { name: "Members of data-eng" }).getByRole("listitem");

test("the team page shows its role in each workspace, its members and what it can use", async ({ page }) => {
  await open(page, `/org/teams/${DATA_ENG?.id}`, ALL_WORKSPACES);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("data-eng");
  const roles = page.getByRole("list", { name: "Role of the team" }).getByRole("listitem");
  await expect(roles).toHaveText([
    /Role in acme\s*Operator: .*Change/s,
    /Role in beta\s*No role yet\s*Change/s,
    /Role in samples\s*Admin: .*Change/s,
  ]);
  await expect(memberRows(page)).toHaveText([/ci-deploy\s*Service account/, /Lena Fischer.*uspended/s, /Priya Shah/]);
  await expect(memberRows(page).nth(2).getByRole("link")).toHaveAttribute("href", `/org/people/${PRIYA?.id}`);
  await expect(page.getByRole("link", { name: "In acme" })).toHaveAttribute("href", `/w/acme/access/${DATA_ENG?.id}`);
});

test("Change gives the team another role in that workspace", async ({ page }) => {
  const role = `/api/v1/w/${WORKSPACE_ID}/role-bindings/${DATA_ENG?.id}`;
  const stubs = await open(page, `/org/teams/${DATA_ENG?.id}`, { [`PUT ${role}`]: { json: { items: [] } } });
  await page.getByRole("button", { name: "Change role in acme" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByRole("radio", { name: /Operator/ })).toBeChecked();
  await dialog.getByRole("radio", { name: /Viewer/ }).check();
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("status")).toContainText("data-eng has a new role in acme: Viewer");
  expect(sentTo(stubs, "PUT", role).map((s) => s.request.postDataJSON())).toEqual([{ roles: ["viewer"] }]);
});

test("Give access opens for the team, from its menu", async ({ page }) => {
  await open(page, `/org/teams/${DATA_ENG?.id}`);
  await choose(page, "data-eng", "Give access");
  await expect(page.getByRole("dialog", { name: /Give access/ })).toBeVisible();
});

test("Add people offers the active and invited people not yet in it and adds the one chosen", async ({ page }) => {
  const stubs = await open(page, `/org/teams/${DATA_ENG?.id}`);
  await page.getByRole("button", { name: "Add people" }).click();
  const who = page.getByRole("combobox", { name: "Person to add" });
  await expect(who).toBeFocused();
  await expect(who.getByRole("option")).toHaveText([
    "Choose a person",
    "Asha Rao (asha@example.com)",
    "Meera Kapoor (meera.kapoor@example.com)",
  ]);
  await page.getByRole("button", { name: "Add", exact: true }).click();
  await expect(page.getByText("Choose a person to add.")).toBeVisible();
  await who.selectOption({ label: "Meera Kapoor (meera.kapoor@example.com)" });
  await page.getByRole("button", { name: "Add", exact: true }).click();
  await expect(page.getByRole("status")).toHaveText("Added Meera Kapoor to data-eng.");
  const sent = sentTo(stubs, "POST", `/api/v1/org/teams/${DATA_ENG?.id}/members`);
  expect(sent.map((s) => s.request.postDataJSON())).toEqual([{ principal: PEOPLE.items[2]?.id }]);
  expect(await sent[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
});

test("a person already in the team is said in the page's words", async ({ page }) => {
  await open(page, `/org/teams/${DATA_ENG?.id}`, {
    [`POST /api/v1/org/teams/${DATA_ENG?.id}/members`]: { status: 409, json: ERROR("conflict") },
  });
  await page.getByRole("button", { name: "Add people" }).click();
  await page.getByRole("combobox", { name: "Person to add" }).selectOption({ label: "Asha Rao (asha@example.com)" });
  await page.getByRole("button", { name: "Add", exact: true }).click();
  await expect(page.getByRole("alert")).toHaveText("Asha Rao is already a member of data-eng.");
});

test("Remove asks first, naming the member, then takes them out", async ({ page }) => {
  const stubs = await open(page, `/org/teams/${DATA_ENG?.id}`);
  await page.getByRole("button", { name: "Remove Priya Shah from data-eng" }).click();
  const dialog = page.getByRole("dialog", { name: "Remove Priya Shah from data-eng?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("their own roles stay");
  await dialog.getByRole("button", { name: "Remove" }).click();
  await expect(page.getByRole("status")).toHaveText("Removed Priya Shah from data-eng.");
  expect(sentTo(stubs, "DELETE", `/api/v1/org/teams/${DATA_ENG?.id}/members/${PRIYA?.id}`)).toHaveLength(1);
});

test("Rename sends the name with the version read; a name taken and a stale version are said", async ({ page }) => {
  const stubs = await open(page, `/org/teams/${DATA_ENG?.id}`);
  await choose(page, "data-eng", "Rename");
  const name = page.getByRole("textbox", { name: "New name" });
  await expect(name).toHaveValue("data-eng");
  await name.fill("PLATFORM");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toHaveText("There is already a team named PLATFORM. Pick another name.");
  await name.fill("data-platform");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("status")).toHaveText("Renamed to data-platform.");
  const patch = sentTo(stubs, "PATCH", `/api/v1/org/teams/${DATA_ENG?.id}`);
  expect(patch.map((p) => p.request.postDataJSON())).toEqual([{ name: "PLATFORM" }, { name: "data-platform" }]);
  expect(await patch[1]?.request.headerValue("If-Match")).toBe('"4"');
});

test("a rename made stale by someone else's change says so and reads the team again", async ({ page }) => {
  const stubs = await open(page, `/org/teams/${DATA_ENG?.id}`, {
    [`PATCH /api/v1/org/teams/${DATA_ENG?.id}`]: { status: 412, json: ERROR("precondition_failed") },
  });
  const reads = () => sentTo(stubs, "GET", `/api/v1/org/teams/${DATA_ENG?.id}`).length;
  const before = reads();
  await choose(page, "data-eng", "Rename");
  await page.getByRole("textbox", { name: "New name" }).fill("data-platform");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toContainText("Someone else changed data-eng");
  await expect(page.getByRole("textbox", { name: "New name" })).toHaveValue("data-platform");
  await expect.poll(reads).toBeGreaterThan(before);
});

test("after a stale rename the next save sends the team's version read again", async ({ page }) => {
  const key = `PATCH /api/v1/org/teams/${DATA_ENG?.id}`;
  const overrides: Overrides = { [key]: { status: 412, json: ERROR("precondition_failed") } };
  const stubs = await open(page, `/org/teams/${DATA_ENG?.id}`, overrides);
  await choose(page, "data-eng", "Rename");
  await page.getByRole("textbox", { name: "New name" }).fill("data-platform");
  overrides[`GET /api/v1/org/teams/${DATA_ENG?.id}`] = { json: { ...DATA_ENG, version: 7 } };
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toContainText("Someone else changed data-eng");
  delete overrides[key];
  await page.getByRole("button", { name: "Save" }).click();
  const patches = () => sentTo(stubs, "PATCH", `/api/v1/org/teams/${DATA_ENG?.id}`);
  await expect.poll(() => patches().length).toBe(2);
  const patch = patches();
  expect(await Promise.all(patch.map((p) => p.request.headerValue("If-Match")))).toEqual([
    `"${DATA_ENG?.version}"`,
    '"7"',
  ]);
});

test("Delete asks first, sends the version read and goes back to the list", async ({ page }) => {
  const stubs = await open(page, `/org/teams/${DATA_ENG?.id}`);
  await choose(page, "data-eng", "Delete");
  const dialog = page.getByRole("dialog", { name: "Delete the team data-eng?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("Its 3 members lose the roles and grants the team gave");
  await dialog.getByRole("button", { name: "Delete" }).click();
  await expect(page).toHaveURL("/org/teams");
  const sent = sentTo(stubs, "DELETE", `/api/v1/org/teams/${DATA_ENG?.id}`);
  expect(sent).toHaveLength(1);
  expect(await sent[0]?.request.headerValue("If-Match")).toBe('"4"');
});

test("a delete made stale says so and stays on the team", async ({ page }) => {
  await open(page, `/org/teams/${DATA_ENG?.id}`, {
    [`DELETE /api/v1/org/teams/${DATA_ENG?.id}`]: { status: 412, json: ERROR("precondition_failed") },
  });
  await choose(page, "data-eng", "Delete");
  await page.getByRole("dialog").getByRole("button", { name: "Delete" }).click();
  await expect(page.getByRole("alert")).toContainText("Someone else changed data-eng since you opened it");
  await expect(page).toHaveURL(`/org/teams/${DATA_ENG?.id}`);
});

test("an empty team says so, and its delete says nobody is in it", async ({ page }) => {
  await open(page, `/org/teams/${ON_CALL?.id}`);
  await expect(page.getByText("Nobody is in this team yet.")).toBeVisible();
  // In neither workspace.
  await expect(page.getByText("No role yet")).toHaveCount(2);
  await choose(page, "on-call", "Delete");
  await expect(page.getByRole("dialog")).toContainText("Nobody is in it;");
});

test("an unknown team says so and links back to the list", async ({ page }) => {
  await open(page, "/org/teams/team_nobody");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("No such team");
  await expect(page.getByRole("link", { name: "All teams" })).toHaveAttribute("href", "/org/teams");
});

test("a rename that answers after its page went to another team leaves that team's page and form alone", async ({
  page,
}) => {
  const stubs = await open(page, `/org/teams/${ON_CALL?.id}`);
  const path = `/api/v1/org/teams/${DATA_ENG?.id}`;
  let release = () => {};
  const held = new Promise<void>((r) => (release = r));
  await page.route(`**${path}`, async (route) => {
    if (route.request().method() !== "PATCH") return route.fallback();
    await held;
    await route.fallback();
  });
  await page.getByRole("link", { name: "Teams" }).first().click();
  await teamRows(page).getByRole("link", { name: "data-eng" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("data-eng");
  await choose(page, "data-eng", "Rename");
  await page.getByRole("textbox", { name: "New name" }).fill("data-platform");
  const renaming = page.waitForRequest((r) => r.method() === "PATCH");
  await page.getByRole("button", { name: "Save" }).click();
  await renaming;
  // Straight to the other's page, which is cached: the same page instance, without the list between.
  await page.evaluate(() => history.go(-2));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("on-call");
  await choose(page, "on-call", "Rename");
  const name = page.getByRole("textbox", { name: "New name" });
  await name.fill("on-call-eu");
  release();
  await expect.poll(() => sentTo(stubs, "PATCH", path).length).toBe(1);
  await stubs.settled();
  await expect(name).toHaveValue("on-call-eu");
  await expect(page.getByText("Renamed to data-platform.")).toHaveCount(0);
});

test("a stale rename refused after its page went to another team says nothing on that team's form", async ({
  page,
}) => {
  const path = `/api/v1/org/teams/${DATA_ENG?.id}`;
  const stubs = await open(page, `/org/teams/${ON_CALL?.id}`, {
    [`PATCH ${path}`]: { status: 412, json: ERROR("precondition_failed") },
  });
  let release = () => {};
  const held = new Promise<void>((r) => (release = r));
  await page.route(`**${path}`, async (route) => {
    if (route.request().method() !== "PATCH") return route.fallback();
    await held;
    await route.fallback();
  });
  await page.getByRole("link", { name: "Teams" }).first().click();
  await teamRows(page).getByRole("link", { name: "data-eng" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("data-eng");
  await choose(page, "data-eng", "Rename");
  await page.getByRole("textbox", { name: "New name" }).fill("data-platform");
  await page.getByRole("button", { name: "Save" }).click();
  await page.evaluate(() => history.go(-2));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("on-call");
  await choose(page, "on-call", "Rename");
  // onSettled reads the open page's holder again; the 412's onError has run before it.
  const reads = () => sentTo(stubs, "GET", `/api/v1/org/teams/${ON_CALL?.id}`).length;
  const before = reads();
  release();
  await expect.poll(reads).toBeGreaterThan(before);
  await expect(page.getByRole("textbox", { name: "New name" })).toHaveValue("on-call");
  await expect(page.getByRole("alert")).toHaveCount(0);
});
