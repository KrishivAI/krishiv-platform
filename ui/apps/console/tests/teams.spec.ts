// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Teams (wireframes teams.html and team.html): the list with members, workspace roles and the search; New team opens
// the team made, a name another team has is refused in the page's words; the team page with its members (a person
// linked, their state, a service principal), Add people from those not yet in it, Remove and Delete asking first,
// Rename and Delete with If-Match and a 412 said; a person's teams link to the team; an unknown id; no access for a
// member who is not an admin.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { nextPoll, NOW, PEOPLE, runningClock, stubApi, TEAMS, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const DATA_ENG = TEAMS.items[1];
const ON_CALL = TEAMS.items[2];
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

test("the list shows each team's members, workspace roles and when it was made, by name", async ({ page }) => {
  await open(page, "/org/teams");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Teams");
  await expect(page.getByText("4 teams in the organization.")).toBeVisible();
  const rows = page.getByRole("region", { name: "Teams" }).getByRole("row");
  await expect(rows).toHaveCount(5);
  await expect(rows.nth(1).getByRole("cell")).toHaveText(["analytics", "2", "acme: Viewer", "Oct 1, 2026"]);
  await expect(rows.nth(2).getByRole("cell")).toHaveText([
    "data-eng",
    "3",
    "acme: Operatorsamples: Admin",
    "Sep 15, 2026",
  ]);
  await expect(rows.nth(3).getByRole("cell")).toHaveText(["on-call", "0", "", "Nov 20, 2026"]);
  await expect(rows.nth(2).getByRole("link", { name: "data-eng" })).toHaveAttribute(
    "href",
    `/org/teams/${DATA_ENG?.id}`,
  );
});

test("a member added elsewhere moves the team's member count while the list is open", async ({ page }) => {
  const overrides: Overrides = {};
  await runningClock(page);
  const stubs = await stubApi(page, overrides);
  await page.goto("/org/teams");
  await stubs.settled();
  const analytics = page.getByRole("region", { name: "Teams" }).getByRole("row").nth(1).getByRole("cell");
  await expect(analytics.nth(1)).toHaveText("2");
  overrides["GET /api/v1/org/teams"] = {
    json: { ...TEAMS, items: TEAMS.items.map((t) => (t.name === "analytics" ? { ...t, member_count: 3 } : t)) },
  };
  await nextPoll(page);
  await expect(analytics.nth(1)).toHaveText("3");
});

test("the search keeps the teams whose name holds the text, and says when none does", async ({ page }) => {
  await open(page, "/org/teams");
  const search = page.getByRole("searchbox", { name: "Find a team" });
  await search.fill("DATA");
  await expect(page.getByRole("region", { name: "Teams" }).getByRole("link")).toHaveText(["data-eng"]);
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
  await expect(page.getByText("Only organization admins manage teams")).toBeVisible();
  await expect(page.getByRole("button", { name: "New team" })).toHaveCount(0);
});

test("the team page shows its members with kind and state, and its workspaces with the role", async ({ page }) => {
  await open(page, `/org/teams/${DATA_ENG?.id}`);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("data-eng");
  const meta = page.getByRole("group", { name: "About this team" });
  await expect(meta).toContainText(/Members\s*3/);
  await expect(meta).toContainText(/Workspaces\s*2/);
  await expect(meta).toContainText(/Created\s*Sep 15, 2026/);
  const rows = page.getByRole("region", { name: "Members of data-eng" }).getByRole("row");
  await expect(rows.nth(1).getByRole("cell").nth(0)).toHaveText(/ci-deploy\s*Service principal/);
  await expect(rows.nth(2).getByRole("cell").nth(0)).toContainText("Lena Fischer");
  await expect(rows.nth(2).getByRole("cell").nth(1)).toHaveText("Suspended");
  await expect(rows.nth(3).getByRole("link", { name: "Priya Shah" })).toHaveAttribute(
    "href",
    `/org/people/${PRIYA?.id}`,
  );
  await expect(rows.nth(3).getByRole("cell").nth(2)).toHaveText("Oct 3, 2026");
  await expect(page.getByRole("list", { name: "Workspaces" }).getByRole("listitem")).toHaveText([
    "acme: Operator",
    "samples: Admin",
  ]);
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
  await expect(page.getByText("The team is not a member of any workspace.")).toBeVisible();
  await choose(page, "data-eng", "Delete");
  await expect(page.getByRole("dialog")).toContainText("Nobody is in it;");
});

test("a team on a person's page opens the team", async ({ page }) => {
  await open(page, `/org/people/${PRIYA?.id}?tab=teams`);
  await page.getByRole("list", { name: "Teams of Priya Shah" }).getByRole("link", { name: "data-eng" }).click();
  await expect(page).toHaveURL(`/org/teams/${DATA_ENG?.id}`);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("data-eng");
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
  await page.getByRole("region", { name: "Teams" }).getByRole("link", { name: "data-eng" }).click();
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
  await page.getByRole("region", { name: "Teams" }).getByRole("link", { name: "data-eng" }).click();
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
