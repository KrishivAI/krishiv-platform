// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Workspace access: the people and the groups with their role here, found by the server a page at a time; adding a
// person as viewer, found by any workspace admin's search of the organization; changing a role, one's own only after
// asking; removing a member; who can reach an object, what is missing and giving it; the object's grants, giving and
// removing; "not found" for anyone who is not a workspace admin.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import {
  CAPABILITIES,
  GRANTS,
  ME,
  NIGHTLY,
  NOW,
  PEOPLE,
  stubApi,
  TEAMS,
  THROUGH_TEAM,
  WS_MEMBERS,
  type Overrides,
} from "./stubs";
import { fitsEverywhere } from "./widths";

const OBJECT = "table/main.ops.readings";
/** The same object as the page says it. */
const NAMED = "table main.ops.readings";
const PRIYA = PEOPLE.items[3];
const PLATFORM = TEAMS.items[3];
const id = (name: string) => WS_MEMBERS.items.find((x) => x.name === name)?.id ?? "";

async function open(page: Page, query = "", overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(`/w/acme/access${query}`);
  await stubs.settled();
  return stubs;
}
const sentTo = (stubs: Awaited<ReturnType<typeof open>>, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);
const EXPLAIN_API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain";
const GRANTS_API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/grants";
const MEMBERS_API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/members";
const tab = (page: Page, name: string) => page.getByRole("navigation", { name: "Access" }).getByRole("link", { name });
const members = (page: Page) => page.getByRole("region", { name: "Members of this workspace" });
const groups = (page: Page) => page.getByRole("region", { name: "Groups of this workspace" });
const giveDialog = (page: Page) => page.getByRole("dialog", { name: /^Give access to/ });
const addDialog = (page: Page) => page.getByRole("dialog", { name: "Add people" });
/** Opens a member's menu and asks to remove them. */
async function askRemove(page: Page, name: string) {
  await page.getByRole("button", { name: `More actions: ${name}` }).click();
  await page.getByRole("menuitem", { name: "Remove from this workspace" }).click();
}

test("People and Groups list who is in the workspace with their role, and an organization admin read-only", async ({
  page,
}) => {
  const stubs = await open(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Access");
  const rows = members(page).getByRole("row");
  await expect(rows).toHaveCount(6);
  await expect(page.getByRole("combobox", { name: "Role of ci-deploy" })).toHaveValue("");
  const dana = rows.filter({ hasText: "Dana Ito" });
  await expect(dana.getByRole("cell")).toHaveText(["Dana Ito", "Person", "Organization admin", ""]);
  await expect(tab(page, "People")).toHaveAttribute("aria-current", "page");

  const search = page.getByRole("searchbox", { name: "Find by name or address" });
  await search.fill("LENA");
  await expect(rows).toHaveCount(2);
  const asked = sentTo(stubs, "GET", MEMBERS_API).map((s) => new URL(s.request.url()).searchParams.get("q"));
  expect(asked).toContain("LENA");
  await search.fill("nobody");
  await expect(page.getByText("Nobody matches")).toBeVisible();
  await page.getByRole("button", { name: "Clear filters" }).click();
  await expect(rows).toHaveCount(6);

  await tab(page, "Groups").click();
  await expect(page).toHaveURL(/\?tab=groups$/);
  await expect(groups(page).getByRole("row")).toHaveCount(3);
  await expect(page.getByRole("combobox", { name: "Role of data-eng" })).toHaveValue("operator");
});

test("who is in only through a group is listed with the group and its role, and has nothing to change here", async ({
  page,
}) => {
  const json = { items: [...WS_MEMBERS.items, THROUGH_TEAM] };
  const stubs = await open(page, "", { [`GET ${MEMBERS_API}`]: { json } });
  const row = members(page).getByRole("row").filter({ hasText: "Priya Shah" });
  await expect(row.getByRole("cell").nth(2)).toHaveText(/^Operator\s+through data-eng$/);
  await expect(row.getByRole("combobox")).toHaveCount(0);
  await expect(row.getByRole("button")).toHaveCount(0);
  const asked = sentTo(stubs, "GET", MEMBERS_API).map((s) => new URL(s.request.url()).searchParams);
  expect(asked.some((q) => q.get("include") === "team_members")).toBe(true);
  await row.getByRole("link", { name: "Priya Shah" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Priya Shah");
});

test("a long list is read a page at a time; a page that fails keeps what is shown", async ({ page }) => {
  const [first, ...rest] = WS_MEMBERS.items.filter((x) => x.principal.kind === "person");
  const overrides: Overrides = { [`GET ${MEMBERS_API}`]: { json: { items: [first], next_page_token: "p2" } } };
  const stubs = await open(page, "", overrides);
  const rows = members(page).getByRole("row");
  await expect(rows.filter({ hasText: "Asha Rao" })).toBeVisible();
  await expect(rows.filter({ hasText: "Lena Fischer" })).toHaveCount(0);
  overrides[`GET ${MEMBERS_API}`] = { status: 409, json: ERROR("conflict") };
  await page.getByRole("button", { name: "Show more" }).click();
  await expect(page.getByRole("button", { name: "Try again" })).toBeVisible();
  await expect(rows.filter({ hasText: "Asha Rao" })).toBeVisible();
  overrides[`GET ${MEMBERS_API}`] = { json: { items: rest } };
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(rows.filter({ hasText: "Lena Fischer" })).toBeVisible();
  await expect(rows.filter({ hasText: "Asha Rao" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Show more" })).toHaveCount(0);
  const tokens = sentTo(stubs, "GET", MEMBERS_API).map((s) => new URL(s.request.url()).searchParams.get("page_token"));
  expect(tokens).toContain("p2");
});

/** Opens Add people, searches and picks the match whose label starts with `name`. */
async function find(page: Page, text: string, name: string) {
  await page.getByRole("button", { name: "Add people" }).click();
  await page.getByRole("searchbox", { name: "Person, team or service principal" }).fill(text);
  await page.getByRole("radio", { name }).check();
}
const add = (page: Page) => addDialog(page).getByRole("button", { name: "Add", exact: true }).click();

test("a person is added as viewer: the membership, then the role", async ({ page }) => {
  // Any workspace admin searches the organization; the people list, an organization admin's, is not asked for.
  const stubs = await open(page, "", { "GET /api/v1/me": { json: { ...ME, organization_admin: false } } });
  await page.getByRole("button", { name: "Add people" }).click();
  const who = page.getByRole("searchbox", { name: "Person, team or service principal" });
  await expect(who).toBeFocused();
  await add(page);
  await expect(page.getByText("Choose who to add.")).toBeVisible();
  await expect(who).toBeFocused();
  await who.fill(" P ");
  await expect(page.getByRole("status").getByText("2 found.")).toBeVisible();
  await expect(page.getByRole("group", { name: "Choose who to add" }).getByRole("radio")).toHaveCount(2);
  const priya = page.getByRole("radio", { name: "Priya Shah priya.shah@example.com" });
  // A choice is dropped when the search text changes: Enter before the new answer cannot add the earlier one. The
  // error goes with the next choice.
  await priya.check();
  await who.fill("P");
  await expect(priya).not.toBeChecked();
  await add(page);
  await expect(page.getByText("Choose who to add.")).toBeVisible();
  expect(sentTo(stubs, "POST", "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/members")).toEqual([]);
  await priya.check();
  await expect(page.getByText("Choose who to add.")).toHaveCount(0);
  await add(page);
  await expect(page.getByRole("status").getByText("Priya Shah is a member now.")).toBeVisible();
  // The form is ready for the next one.
  await expect(who).toHaveValue("");
  await expect(who).toBeFocused();
  const added = sentTo(stubs, "POST", "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/members");
  expect(added.map((s) => s.request.postDataJSON())).toEqual([{ principal: PRIYA?.id }]);
  expect(await added[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
  const bound = sentTo(stubs, "PUT", `/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/role-bindings/${PRIYA?.id}`);
  expect(bound.map((s) => s.request.postDataJSON())).toEqual([{ roles: ["viewer"] }]);
  expect(sentTo(stubs, "GET", "/api/v1/org/people")).toHaveLength(0);
  expect(sentTo(stubs, "GET", "/api/v1/org/teams")).toHaveLength(0);
});

test("a service principal is found and added; a member, an invited person and an empty team are not found", async ({
  page,
}) => {
  const stubs = await open(page);
  await page.getByRole("button", { name: "Add people" }).click();
  const who = page.getByRole("searchbox", { name: "Person, team or service principal" });
  for (const text of ["asha", "meera", "on-call"]) {
    await who.fill(text);
    await expect(page.getByRole("status").getByText("No match that is not already a member here.")).toBeVisible();
    await who.fill("");
    await expect(page.getByText("No match that is not already a member here.")).toBeHidden();
  }
  await who.fill("night");
  await page.getByRole("radio", { name: "nightly-load Service principal" }).check();
  await add(page);
  await expect(page.getByRole("status").getByText("nightly-load is a member now.")).toBeVisible();
  const added = sentTo(stubs, "POST", "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/members");
  expect(added.map((s) => s.request.postDataJSON())).toEqual([{ principal: NIGHTLY.id }]);
});

test("a full answer says it is cut off, and a search that fails can be tried again", async ({ page }) => {
  const many = Array.from({ length: 20 }, (_, i) => ({ id: `team_many${i}`, kind: "team", name: `many-${i}` }));
  const overrides: Overrides = { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/principals": { json: { items: many } } };
  await open(page, "", overrides);
  await page.getByRole("button", { name: "Add people" }).click();
  const who = page.getByRole("searchbox", { name: "Person, team or service principal" });
  await who.fill("many");
  await expect(page.getByText("20 found among the first 20 matches; type more to narrow them.")).toBeVisible();
  overrides["GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/principals"] = { status: 403, json: ERROR("admin_only") };
  await who.fill("other");
  await expect(page.getByRole("button", { name: "Try again" })).toBeVisible();
  delete overrides["GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/principals"];
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(page.getByText("No match that is not already a member here.")).toBeVisible();
});

test("a role that was not set after the membership is said, and so is a person already in", async ({ page }) => {
  await open(page, "", {
    [`PUT /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/role-bindings/${PLATFORM?.id}`]: {
      status: 400,
      json: ERROR("refused"),
    },
  });
  await find(page, "platform", "platform Team");
  await add(page);
  await expect(page.getByText(/platform is a member, but the role was not set/)).toBeVisible();
  await page.unrouteAll();
  await open(page, "", {
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/members": { status: 409, json: ERROR("conflict") },
  });
  await find(page, "platform", "platform Team");
  await add(page);
  await expect(page.getByText("platform is already a member.")).toBeVisible();
});

test("a role is changed at once, one's own only after asking", async ({ page }) => {
  const stubs = await open(page, "?tab=groups");
  await page.getByRole("combobox", { name: "Role of data-eng" }).selectOption("admin");
  await expect(page.getByRole("status").getByText("data-eng: Admin.")).toBeVisible();
  const bound = sentTo(stubs, "PUT", `/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/role-bindings/${id("data-eng")}`);
  expect(bound.map((s) => s.request.postDataJSON())).toEqual([{ roles: ["admin"] }]);

  await tab(page, "People").click();
  const own = page.getByRole("combobox", { name: "Role of Asha Rao" });
  await own.selectOption("viewer");
  const dialog = page.getByRole("dialog", { name: "Change your own role?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toBeVisible();
  await expect(own).toHaveValue("admin");
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden(); // the first dialog is gone before the next change opens another
  expect(sentTo(stubs, "PUT", `/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/role-bindings/${id("Asha Rao")}`)).toHaveLength(
    0,
  );
  await own.selectOption("");
  await dialog.getByRole("button", { name: "Change my role" }).click();
  await expect(page.getByRole("status").getByText("Asha Rao: Member, no role.")).toBeVisible();
  const mine = sentTo(stubs, "PUT", `/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/role-bindings/${id("Asha Rao")}`);
  expect(mine.map((s) => s.request.postDataJSON())).toEqual([{ roles: [] }]);
});

test("a change right after Escape asks again, before the dialog's close event has run", async ({ page }) => {
  const stubs = await open(page);
  const own = page.getByRole("combobox", { name: "Role of Asha Rao" });
  await own.selectOption("viewer");
  const dialog = page.getByRole("dialog", { name: "Change your own role?" });
  await expect(dialog).toBeVisible();
  // Escape is `cancel`, then the dialog closes at once, but `close` fires only in a later task: a change in
  // between (as on a loaded CI runner) must still open the next dialog.
  await own.evaluate((select: HTMLSelectElement) => {
    const shown = document.querySelector<HTMLDialogElement>("dialog[open]");
    shown?.dispatchEvent(new Event("cancel", { cancelable: true }));
    shown?.close();
    select.value = "";
    select.dispatchEvent(new Event("change", { bubbles: true }));
  });
  await expect(own).toHaveValue("admin");
  // The late `close` of the first dialog has run by now; it must not have closed this one.
  await dialog.getByRole("button", { name: "Change my role" }).click();
  await expect(page.getByRole("status").getByText("Asha Rao: Member, no role.")).toBeVisible();
  const mine = sentTo(stubs, "PUT", `/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/role-bindings/${id("Asha Rao")}`);
  expect(mine.map((s) => s.request.postDataJSON())).toEqual([{ roles: [] }]);
});

test("a role the server refuses stays as it was and says why", async ({ page }) => {
  await open(page, "?tab=groups", {
    [`PUT /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/role-bindings/${id("data-eng")}`]: {
      status: 409,
      json: ERROR("conflict"),
    },
  });
  const role = page.getByRole("combobox", { name: "Role of data-eng" });
  await role.selectOption("viewer");
  await expect(page.getByText(/The role of data-eng was not changed/)).toBeVisible();
  await expect(role).toHaveValue("operator");
});

test("Remove asks, then ends the membership; a refusal says why", async ({ page }) => {
  const stubs = await open(page);
  await askRemove(page, "Lena Fischer");
  await page.getByRole("dialog").getByRole("button", { name: "Remove" }).click();
  await expect(page.getByRole("status").getByText("Lena Fischer is no longer a member.")).toBeVisible();
  expect(sentTo(stubs, "DELETE", `/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/members/${id("Lena Fischer")}`)).toHaveLength(
    1,
  );
  await page.unrouteAll();
  await open(page, "", {
    [`DELETE /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/members/${id("Lena Fischer")}`]: {
      status: 409,
      json: ERROR("conflict"),
    },
  });
  await askRemove(page, "Lena Fischer");
  await page.getByRole("dialog").getByRole("button", { name: "Remove" }).click();
  await expect(page.getByText(/Lena Fischer was not removed/)).toBeVisible();
});

test("an object's grants show their source, the owner and the warnings; only a direct row is removable", async ({
  page,
}) => {
  const stubs = await open(page);
  await tab(page, "Who can reach what").click();
  const object = page.getByRole("textbox", { name: "On" });
  await object.fill("main..readings");
  await page.getByRole("button", { name: "Check" }).click();
  await expect(page.getByText("Enter the object's name, for example main.ops.readings.")).toBeVisible();
  await object.fill("main.ops.readings"); // the kind may be left out
  await page.getByRole("button", { name: "Check" }).click();
  await expect(page).toHaveURL(/object=table(\/|%2F)main\.ops\.readings/);
  const rows = page.getByRole("region", { name: `Grants on ${NAMED}` }).getByRole("row");
  await expect(rows).toHaveCount(4);
  await expect(rows.nth(1).getByRole("cell")).toHaveText([
    "data-eng",
    "write",
    "This object",
    /Dec 31, 2026, 5:00\sPM/,
    "Remove",
  ]);
  await expect(rows.nth(2).getByRole("cell")).toHaveText([
    "analytics",
    "read",
    "Inherited from schema main.ops",
    "No end",
    "",
  ]);
  await expect(rows.nth(3).getByRole("cell")).toHaveText(["Asha Rao", "manage", "Role Admin", "No end", ""]);
  await expect(page.getByText("Owned by Asha Rao.")).toBeVisible();
  await expect(page.getByText(/data-eng also needs use on schema main\.ops/)).toBeVisible();
  await expect(page).toHaveURL(/tab=reach&object=/);
  // Asked about anyone, the grants are the whole answer: no question is recorded.
  expect(sentTo(stubs, "POST", EXPLAIN_API)).toEqual([]);

  await page.getByRole("combobox", { name: "Show grants held by" }).selectOption(id("analytics"));
  await expect
    .poll(() =>
      sentTo(stubs, "GET", "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/grants").map((s) =>
        new URL(s.request.url()).searchParams.get("grantee"),
      ),
    )
    .toEqual([null, id("analytics")]);

  await page.getByRole("button", { name: "Remove write from data-eng" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Remove" }).click();
  await expect(page.getByRole("status").getByText("Removed write from data-eng.")).toBeVisible();
  const gone = sentTo(stubs, "DELETE", "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/grants");
  expect(gone.map((s) => s.request.postDataJSON())).toEqual([
    { object: OBJECT, grantee: id("data-eng"), verbs: ["WRITE"] },
  ]);
});

test("a verb is granted to a member; CREATE asks for the kind it creates", async ({ page }) => {
  const stubs = await open(page, `?tab=reach&object=${OBJECT}`);
  await page.getByRole("button", { name: "Give access" }).click();
  const dialog = giveDialog(page);
  const give = dialog.getByRole("button", { name: "Give access" });
  await give.click();
  await expect(page.getByText("Choose who gets the grant.")).toBeVisible();
  await dialog.getByRole("combobox", { name: "Grant to" }).selectOption(id("Meera Kapoor"));
  await dialog.getByRole("combobox", { name: "Verb" }).selectOption("CREATE");
  await give.click();
  await expect(page.getByText("Enter the kind of object it creates.")).toBeVisible();
  await page.getByRole("textbox", { name: "What it creates" }).fill("table");
  await give.click();
  await expect(page.getByRole("status").getByText("Granted CREATE table to Meera Kapoor.")).toBeVisible();
  await expect(dialog).toBeHidden();
  const sent = sentTo(stubs, "POST", "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/grants");
  expect(sent.map((s) => s.request.postDataJSON())).toEqual([
    { object: OBJECT, grantee: id("Meera Kapoor"), verbs: ["CREATE"], kind: "table" },
  ]);
  expect(await sent[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
});

test("a grant is given with an end; MANAGE has none, and an end the row keeps is said", async ({ page }) => {
  const data = structuredClone(GRANTS);
  const answer = { json: data };
  const stubs = await open(page, `?tab=reach&object=${OBJECT}`, { [`POST ${GRANTS_API}`]: answer });
  const dialog = giveDialog(page);
  const end = dialog.getByLabel("Ends (optional)");
  const give = dialog.getByRole("button", { name: "Give access" });
  const ask = async (verb: string) => {
    await page.getByRole("button", { name: "Give access" }).click();
    await dialog.getByRole("combobox", { name: "Grant to" }).selectOption(id("data-eng"));
    await dialog.getByRole("combobox", { name: "Verb" }).selectOption(verb);
  };
  const sent = () => sentTo(stubs, "POST", GRANTS_API).map((s) => s.request.postDataJSON());
  await ask("WRITE");
  await expect(end).toHaveAccessibleDescription(/^Time zone UTC\. Leave empty for no end/);

  // The time it is now is not in the future.
  await end.fill("2026-11-28T17:41");
  await give.click();
  await expect(page.getByText("Choose a time in the future.")).toBeVisible();
  await expect(end).toBeFocused();
  // Half a date reads as an empty field to a script: it must not be sent as "no end".
  await end.fill("");
  await end.press("1");
  await give.click();
  await expect(page.getByText("Enter a full date and time, or clear the field.")).toBeVisible();
  expect(sent()).toEqual([]);

  const given = { object: OBJECT, grantee: id("data-eng"), verbs: ["WRITE"] };
  await end.fill("2026-12-31T17:00");
  await give.click();
  await expect(page.getByRole("status")).toHaveText(/^Granted write to data-eng until Dec 31, 2026, 5:00\sPM\.$/);
  await expect(dialog).toBeHidden();
  expect(sent()).toEqual([{ ...given, expires_at: "2026-12-31T17:00:00.000Z" }]);

  // Without an end none is sent; the row keeps the one it had, and the answer says which.
  for (const row of data.items) if (row.expires_at) row.expires_at = "2027-01-15T08:00:00Z";
  await ask("WRITE");
  await expect(end).toHaveValue(""); // each opening starts empty
  await give.click();
  await expect(page.getByRole("status")).toHaveText(/^Granted write to data-eng until Jan 15, 2027, 8:00\sAM\.$/);
  expect(sent()[1]).toEqual(given);

  await ask("WRITE");
  await end.fill("2026-12-31T17:00");
  await dialog.getByRole("combobox", { name: "Verb" }).selectOption("MANAGE");
  await expect(end).toHaveCount(0);
  await give.click();
  await expect(page.getByRole("status")).toHaveText("Granted manage to data-eng.");
  expect(sent()[2]).toEqual({ ...given, verbs: ["MANAGE"] });
});

test("a direct grant's end is changed or taken away; a refusal says why", async ({ page }) => {
  const overrides: Overrides = {};
  const stubs = await open(page, `?tab=reach&object=${OBJECT}`, overrides);
  const dialog = page.getByRole("dialog");
  const end = dialog.getByLabel("Ends (optional)");
  const save = dialog.getByRole("button", { name: "Save" });
  const ask = () => page.getByRole("button", { name: "Change end of write for data-eng" }).click();
  const sent = () => sentTo(stubs, "POST", GRANTS_API).map((s) => s.request.postDataJSON().expires_at);
  // Only the direct row has one to change.
  await expect(page.getByRole("button", { name: /^Change end/ })).toHaveCount(1);

  await ask();
  await expect(dialog).toContainText("When does write for data-eng end?");
  await expect(end).toHaveValue("2026-12-31T17:00");
  await save.click();
  await expect(page.getByRole("status")).toHaveText(/^The end of write for data-eng is now Dec 31, 2026, 5:00\sPM\.$/);

  await ask();
  await end.fill("2026-11-01T09:00");
  await save.click();
  await expect(dialog.getByText("Choose a time in the future.")).toBeVisible();
  // Half a date: the field says so, not the browser, and nothing is sent.
  await end.fill("");
  await end.press("1");
  await save.click();
  await expect(dialog.getByText("Enter a full date and time, or clear the field.")).toBeVisible();
  await expect(end).toBeFocused();
  expect(sent()).toHaveLength(1);
  await end.fill("2026-12-05T09:30");
  await save.click();
  await expect(page.getByRole("status")).toHaveText(/^The end of write for data-eng is now Dec 5, 2026, 9:30\sAM\.$/);

  await ask();
  // Opened again, it shows the row's end, not what was typed before.
  await expect(end).toHaveValue("2026-12-31T17:00");
  await end.fill("");
  await save.click();
  await expect(page.getByRole("status")).toHaveText("There is no end to write for data-eng now.");
  // Saved as it was, the end keeps its seconds.
  expect(sent()).toEqual(["2026-12-31T17:00:30Z", "2026-12-05T09:30:00.000Z", null]);

  overrides[`POST ${GRANTS_API}`] = { status: 409, json: ERROR("conflict") };
  await ask();
  await save.click();
  await expect(dialog).toBeHidden();
  await expect(page.getByText(/^The end of write for data-eng was not changed\. /)).toBeVisible();
});

test("a grant's end is not set once another person is signed in", async ({ page }) => {
  const overrides: Overrides = {};
  const stubs = await open(page, `?tab=reach&object=${OBJECT}`, overrides);
  await page.getByRole("button", { name: "Change end of write for data-eng" }).click();
  overrides["GET /api/v1/me"] = { json: { ...ME, id: "usr_ben", name: "Ben Ito" } };
  const asked = () => stubs.sent.filter((s) => s.path === "/api/v1/me").length;
  const before = asked();
  await page.getByRole("dialog").getByRole("button", { name: "Save" }).click();
  await expect.poll(asked).toBeGreaterThan(before);
  await page.waitForTimeout(500);
  expect(sentTo(stubs, "POST", GRANTS_API)).toEqual([]);
});

test("an end is not set on a grant that was removed, or ended, while the dialog was open", async ({ page }) => {
  const overrides: Overrides = {};
  const stubs = await open(page, `?tab=reach&object=${OBJECT}`, overrides);
  const rows = page.getByRole("region", { name: `Grants on ${NAMED}` }).getByRole("row");
  const change = page.getByRole("button", { name: "Change end of write for data-eng" });
  const save = page.getByRole("dialog").getByRole("button", { name: "Save" });
  const posts = () => sentTo(stubs, "POST", GRANTS_API);

  // The list cannot be read again: nothing is written.
  await change.click();
  overrides[`GET ${GRANTS_API}`] = { status: 409, json: ERROR("conflict") };
  await save.click();
  await expect(page.getByText(/^The end of write for data-eng was not changed\. /)).toBeVisible();
  expect(posts()).toEqual([]);
  delete overrides[`GET ${GRANTS_API}`];
  await page.reload();

  // Ended by now, while the server still lists it.
  const [first, ...rest] = GRANTS.items;
  await change.click();
  overrides[`GET ${GRANTS_API}`] = {
    json: { ...GRANTS, items: [{ ...first, expires_at: "2026-11-28T17:40:00Z" }, ...rest] },
  };
  await save.click();
  await expect(page.getByRole("alert")).toContainText("data-eng no longer has the grant of write");
  await expect(rows.nth(1)).toContainText("Ended");
  expect(posts()).toEqual([]);
  delete overrides[`GET ${GRANTS_API}`];
  await page.reload();

  await change.click();
  overrides[`GET ${GRANTS_API}`] = { json: { ...GRANTS, items: rest } };
  await save.click();
  await expect(page.getByRole("alert")).toContainText("data-eng no longer has the grant of write");
  await expect(page.getByRole("dialog")).toBeHidden();
  await expect(rows).toHaveCount(3);
  await expect(rows.filter({ hasText: "data-eng" })).toHaveCount(0);
  await expect(page.getByRole("status")).toHaveCount(0);
  expect(posts()).toEqual([]);

  // The next grant takes the sentence away.
  await page.getByRole("button", { name: "Give access" }).click();
  await giveDialog(page).getByRole("combobox", { name: "Grant to" }).selectOption(id("data-eng"));
  await giveDialog(page).getByRole("button", { name: "Give access" }).click();
  await expect(page.getByRole("status")).toContainText("Granted read to data-eng");
  await expect(page.getByText("no longer has the grant")).toHaveCount(0);
});

test("an end is not set on a grant that ends while it is read who is signed in", async ({ page }) => {
  const stubs = await open(page, `?tab=reach&object=${OBJECT}`);
  await page.getByRole("button", { name: "Change end of write for data-eng" }).click();
  await page.route(
    (url) => url.pathname === "/api/v1/me",
    async (route) => {
      await page.clock.setFixedTime(new Date("2026-12-31T17:01:00Z"));
      await route.fallback();
    },
  );
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("Ends (optional)").fill("");
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toContainText("data-eng no longer has the grant of write");
  expect(sentTo(stubs, "POST", GRANTS_API)).toEqual([]);
});

test("Back to another object shows that object's name and grants", async ({ page }) => {
  await open(page, `?tab=reach&object=${OBJECT}`);
  const field = page.getByRole("textbox", { name: "On" });
  await expect(field).toHaveValue(OBJECT);
  // Another address of the same page, as a link gives it: the page stays, only its query changes.
  await page.evaluate(() => {
    const link = document.createElement("a");
    link.href = `${location.pathname}?tab=reach&object=table/main.ops.none`;
    link.textContent = "another object";
    document.querySelector("main")?.append(link);
  });
  await page.getByRole("link", { name: "another object" }).click();
  await expect(field).toHaveValue("table/main.ops.none");
  await expect(page.getByText("There is no table main.ops.none, or you cannot see it.")).toBeVisible();
  await page.goBack();
  await expect(field).toHaveValue(OBJECT);
  await expect(page.getByText("There is no table main.ops.none")).toHaveCount(0);
});

test("an object that is not there is said so", async ({ page }) => {
  await open(page, "?tab=reach&object=table/main.ops.none");
  await expect(page.getByText("There is no table main.ops.none, or you cannot see it.")).toBeVisible();
});

test("a grant that needs use above it offers that grant, ready to give", async ({ page }) => {
  const stubs = await open(page, `?tab=reach&object=${OBJECT}`);
  const offer = page.getByRole("button", { name: "Give use on schema main.ops" });
  await expect(offer).toBeVisible();
  await fitsEverywhere(page, page.getByRole("main"));
  await offer.click();
  const dialog = page.getByRole("dialog", { name: "Give access to schema main.ops" });
  await expect(dialog.getByRole("combobox", { name: "Grant to" })).toHaveValue(id("data-eng"));
  await expect(dialog.getByRole("combobox", { name: "Verb" })).toHaveValue("USE");
  await dialog.getByRole("button", { name: "Give access" }).click();
  await expect(page.getByRole("status")).toContainText("Granted use to data-eng");
  expect(sentTo(stubs, "POST", GRANTS_API).map((s) => s.request.postDataJSON())).toEqual([
    { object: "schema/main.ops", grantee: id("data-eng"), verbs: ["USE"] },
  ]);
});

test("a check says why a viewer cannot write a table, and gives what is missing", async ({ page }) => {
  const stubs = await open(page, "?tab=reach");
  await expect(page.getByRole("combobox", { name: "Do" })).toBeDisabled(); // anyone: there is no verb to ask about
  await page.getByRole("combobox", { name: "Who" }).selectOption(id("Meera Kapoor"));
  await page.getByRole("combobox", { name: "Do" }).selectOption("WRITE");
  await page.getByRole("textbox", { name: "On" }).fill(OBJECT);
  await page.getByRole("button", { name: "Check" }).click();
  await expect(page.getByText(`Meera Kapoor cannot write ${NAMED}: write on ${NAMED} is missing.`)).toBeVisible();
  await expect(page.getByRole("list", { name: "How it was decided" }).getByRole("listitem")).toHaveText([
    "read on schema main.ops, through team analytics",
    `write on ${NAMED} is missing`,
  ]);
  const asked = sentTo(stubs, "POST", "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain");
  expect(asked.map((s) => s.request.postDataJSON())).toEqual([
    { principal: id("Meera Kapoor"), verb: "WRITE", object: OBJECT },
  ]);
  await page.getByRole("button", { name: `Give write on ${NAMED}` }).click();
  const dialog = giveDialog(page);
  await expect(dialog.getByRole("combobox", { name: "Grant to" })).toHaveValue(id("Meera Kapoor"));
  await expect(dialog.getByRole("combobox", { name: "Verb" })).toHaveValue("WRITE");
  await dialog.getByRole("button", { name: "Give access" }).click();
  await expect(page.getByRole("status").getByText("Granted write to Meera Kapoor.")).toBeVisible();
  // The same question is asked again, so the answer on the page is the new one.
  await expect.poll(() => sentTo(stubs, "POST", EXPLAIN_API).length).toBe(2);
});

test("a missing use on the parent is what a check names and gives", async ({ page }) => {
  await open(page, "?tab=reach", {
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain": {
      json: {
        allowed: false,
        chain: [
          { object: OBJECT, verb: "READ", held_by: "direct", expires_at: "2026-12-31T17:00:00Z" },
          { object: "schema/main.ops", verb: "USE", held_by: "missing" },
        ],
      },
    },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/grants": { json: GRANTS },
  });
  await page.getByRole("combobox", { name: "Who" }).selectOption(id("Meera Kapoor"));
  await page.getByRole("textbox", { name: "On" }).fill(OBJECT);
  await page.getByRole("button", { name: "Check" }).click();
  await expect(page.getByText(`Meera Kapoor cannot read ${NAMED}: use on schema main.ops is missing.`)).toBeVisible();
  await expect(page.getByRole("list", { name: "How it was decided" }).getByRole("listitem").first()).toHaveText(
    /^read on table main\.ops\.readings, granted directly, until Dec 31, 2026, 5:00\sPM$/,
  );
  // The answer's own button; the warning over the grants below has one for data-eng.
  await page.getByRole("button", { name: "Give use on schema main.ops" }).first().click();
  const dialog = page.getByRole("dialog", { name: "Give access to schema main.ops" });
  await expect(dialog.getByRole("combobox", { name: "Grant to" })).toHaveValue(id("Meera Kapoor"));
  await expect(dialog.getByRole("combobox", { name: "Verb" })).toHaveValue("USE");
});

test("a tab whose code does not load says so without reloading the page, and offers a reload", async ({ page }) => {
  const isChunk = (url: URL) => url.pathname.startsWith("/_app/immutable/") && url.pathname.endsWith(".js");
  const loaded = new Set<string>();
  let failing = false;
  const refused: string[] = [];
  await page.route(isChunk, async (route) => {
    const path = new URL(route.request().url()).pathname;
    if (!failing) loaded.add(path);
    if (loaded.has(path)) return route.continue();
    refused.push(path);
    return route.abort();
  });
  await open(page);
  await expect(tab(page, "Who can reach what")).toBeVisible();
  // The area's menu is a part of its own: it is there before the rest is refused.
  await expect(page.getByRole("complementary", { name: "Settings" }).getByRole("link").first()).toBeVisible();
  failing = true;
  await tab(page, "Who can reach what").click();
  await expect(page.getByRole("heading", { name: "This part of the page did not load" })).toBeVisible();
  // Each file of the tab is asked for once: no retry behind the reader's back.
  expect(refused.length).toBeGreaterThan(0);
  expect(new Set(refused).size).toBe(refused.length);
  failing = false;
  await page.getByRole("main").getByRole("button", { name: "Reload" }).click();
  await expect(page.getByRole("combobox", { name: "Who" })).toBeVisible();
});

test("a check says yes with the chain, and a deactivated principal's state without a grant to add", async ({
  page,
}) => {
  await open(page, "?tab=reach");
  await page.getByRole("combobox", { name: "Who" }).selectOption(id("Meera Kapoor"));
  await page.getByRole("textbox", { name: "On" }).fill(OBJECT);
  await page.getByRole("button", { name: "Check" }).click();
  await expect(page.getByText(`Meera Kapoor can read ${NAMED}.`)).toBeVisible();
  await page.unrouteAll();
  await open(page, "?tab=reach", {
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain": {
      json: { allowed: false, chain: [], state: "deactivated" },
    },
  });
  await page.getByRole("combobox", { name: "Who" }).selectOption(id("Lena Fischer"));
  await page.getByRole("textbox", { name: "On" }).fill(OBJECT);
  await page.getByRole("button", { name: "Check" }).click();
  await expect(page.getByText("Lena Fischer is deactivated, so nothing is allowed.")).toBeVisible();
  await expect(page.getByRole("button", { name: /^Give read/ })).toHaveCount(0);
});

test("anyone whose capability report has no access entry reads not found, and nothing is asked", async ({ page }) => {
  const stubs = await open(page, "", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
      json: { ...CAPABILITIES, pages: CAPABILITIES.pages.filter((e) => e !== "access") },
    },
  });
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Not found");
  expect(sentTo(stubs, "GET", "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/members")).toHaveLength(0);
});

test("people added to acme from People show here when the page is next open, without waiting for it to go stale", async ({
  page,
}) => {
  // Invite sends the workspace's id; this page caches by the name its links use: both are dropped.
  const overrides: Overrides = {
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/members": { status: 201, json: {} },
    "PUT /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/role-bindings/usr_anaexamplecom": { json: { roles: ["viewer"] } },
  };
  const stubs = await open(page, "", overrides);
  await expect(members(page).getByRole("row").nth(1)).toBeVisible();
  await expect(members(page).getByRole("row", { name: /ana@example\.com/ })).toHaveCount(0);
  const reads = () => sentTo(stubs, "GET", "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/members").length;
  const before = reads();
  await page.getByRole("button", { name: "Signed in as Asha Rao. Profile and sign out" }).click();
  await page.getByRole("menuitem", { name: "Settings" }).click();
  await expect(page).toHaveURL(/\/org$/);
  await page.getByRole("navigation", { name: "Settings" }).getByRole("link", { name: "People", exact: true }).click();
  await expect(page).toHaveURL(/\/org\/people$/);
  await page.getByRole("button", { name: "Invite", exact: true }).click();
  await page.getByLabel("People, one per line").fill("ana@example.com");
  await page.getByText("More options").click();
  await page
    .getByRole("dialog", { name: "Invite people" })
    .getByLabel("Workspace", { exact: true })
    .selectOption({ label: "acme" });
  await page.getByRole("button", { name: "Invite 1 person" }).click();
  await expect(page.getByLabel("Invitation link for ana")).toBeVisible();
  const ana = { id: "usr_anaexamplecom", name: "ana", email: "ana@example.com" };
  const row = { ...ana, principal: { id: ana.id, kind: "person", name: ana.name }, added_at: NOW };
  overrides["GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/members"] = {
    json: { ...WS_MEMBERS, items: [...WS_MEMBERS.items, row] },
  };
  await page.goBack();
  await expect(page).toHaveURL(/\/org$/);
  await page.goBack();
  await expect(page).toHaveURL(/\/w\/acme\/access$/);
  await expect.poll(reads).toBeGreaterThan(before);
  await expect(members(page).getByRole("row", { name: /ana@example\.com/ })).toBeVisible();
});
