// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Workspace access: the members with their role here; adding a person as viewer, found by any workspace admin's
// search of the organization; changing a role, one's own only after asking; removing a member; an object's grants,
// granting and removing; explaining why a viewer cannot write a table; "not found" for anyone who is not a workspace
// admin.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { CAPABILITIES, ME, NIGHTLY, NOW, PEOPLE, stubApi, TEAMS, WS_MEMBERS, type Overrides, GRANTS } from "./stubs";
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
const GRANTS_API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/grants";
const tab = (page: Page, name: string) => page.getByRole("navigation", { name: "Access" }).getByRole("link", { name });
const members = (page: Page) => page.getByRole("region", { name: "Members of acme" });

test("Members lists who is in the workspace with their role, and an organization admin read-only", async ({ page }) => {
  await open(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Access");
  const rows = members(page).getByRole("row");
  await expect(rows).toHaveCount(8);
  await expect(page.getByRole("combobox", { name: "Role of data-eng" })).toHaveValue("operator");
  await expect(page.getByRole("combobox", { name: "Role of ci-deploy" })).toHaveValue("");
  const dana = rows.filter({ hasText: "Dana Ito" });
  await expect(dana.getByRole("cell")).toHaveText(["Dana Ito", "Person", "Organization admin", ""]);
  await expect(tab(page, "Members")).toHaveAttribute("aria-current", "page");
  await page.getByRole("searchbox", { name: "Find a member" }).fill("LENA");
  await expect(rows).toHaveCount(2);
  await page.getByRole("searchbox", { name: "Find a member" }).fill("nobody");
  await expect(page.getByText("No member matches")).toBeVisible();
});

/** Opens Add members, searches and picks the match whose label starts with `name`. */
async function find(page: Page, text: string, name: string) {
  await page.getByRole("button", { name: "Add members" }).click();
  await page.getByRole("searchbox", { name: "Person, team or service principal" }).fill(text);
  await page.getByRole("radio", { name }).check();
}
const add = (page: Page) => page.getByRole("button", { name: "Add", exact: true }).click();

test("a person is added as viewer: the membership, then the role", async ({ page }) => {
  // Any workspace admin searches the organization; the people list, an organization admin's, is not asked for.
  const stubs = await open(page, "", { "GET /api/v1/me": { json: { ...ME, organization_admin: false } } });
  await page.getByRole("button", { name: "Add members" }).click();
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
  await page.getByRole("button", { name: "Add members" }).click();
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
  await page.getByRole("button", { name: "Add members" }).click();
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
  const stubs = await open(page);
  await page.getByRole("combobox", { name: "Role of data-eng" }).selectOption("admin");
  await expect(page.getByRole("status").getByText("data-eng: Admin.")).toBeVisible();
  const bound = sentTo(stubs, "PUT", `/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/role-bindings/${id("data-eng")}`);
  expect(bound.map((s) => s.request.postDataJSON())).toEqual([{ roles: ["admin"] }]);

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
  await open(page, "", {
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
  await page.getByRole("button", { name: "Remove Lena Fischer from acme" }).click();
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
  await page.getByRole("button", { name: "Remove Lena Fischer from acme" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Remove" }).click();
  await expect(page.getByText(/Lena Fischer was not removed/)).toBeVisible();
});

test("Grants shows an object's rows with their source, the owner and the warnings; only a direct row is removable", async ({
  page,
}) => {
  const stubs = await open(page);
  await tab(page, "Grants").click();
  await expect(page.getByText("Pick an object")).toBeVisible();
  const object = page.getByRole("textbox", { name: "Object" });
  await object.fill("main..readings");
  await page.getByRole("button", { name: "Show grants" }).click();
  await expect(page.getByText("Enter the object's name, for example main.ops.readings.")).toBeVisible();
  // A name of three parts is a table; the address has the full reference.
  await object.fill("main.ops.readings");
  await page.getByRole("button", { name: "Show grants" }).click();
  const rows = page.getByRole("region", { name: "Grants on table main.ops.readings" }).getByRole("row");
  await expect(rows).toHaveCount(4);
  await expect(rows.nth(1).getByRole("cell")).toHaveText([
    "data-eng",
    "WRITE",
    "This object",
    /Dec 31, 2026, 5:00\sPM/,
    "Remove",
  ]);
  await expect(rows.nth(2).getByRole("cell")).toHaveText([
    "analytics",
    "READ",
    "Inherited from schema main.ops",
    "No end",
    "",
  ]);
  await expect(rows.nth(3).getByRole("cell")).toHaveText(["Asha Rao", "MANAGE", "Role Admin", "No end", ""]);
  await expect(page.getByText("Owned by Asha Rao.")).toBeVisible();
  await expect(page.getByText(/data-eng also needs USE on schema main\.ops and on its catalog/)).toBeVisible();
  await expect(page).toHaveURL(/tab=grants&object=table(\/|%2F)main\.ops\.readings/);

  await page.getByRole("combobox", { name: "Show grants held by" }).selectOption(id("analytics"));
  await expect
    .poll(() =>
      sentTo(stubs, "GET", "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/grants").map((s) =>
        new URL(s.request.url()).searchParams.get("grantee"),
      ),
    )
    .toEqual([null, id("analytics")]);

  await page.getByRole("button", { name: "Remove WRITE from data-eng" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Remove" }).click();
  await expect(page.getByRole("status").getByText("Removed WRITE from data-eng.")).toBeVisible();
  const gone = sentTo(stubs, "DELETE", "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/grants");
  expect(gone.map((s) => s.request.postDataJSON())).toEqual([
    { object: OBJECT, grantee: id("data-eng"), verbs: ["WRITE"] },
  ]);
});

test("a verb is granted to a member; CREATE asks for the kind it creates", async ({ page }) => {
  const stubs = await open(page, `?tab=grants&object=${OBJECT}`);
  await page.getByRole("button", { name: "Grant", exact: true }).click();
  await expect(page.getByText("Choose who gets the grant.")).toBeVisible();
  await page.getByRole("combobox", { name: "Grant to" }).selectOption(id("Meera Kapoor"));
  await page.getByRole("combobox", { name: "Verb" }).selectOption("CREATE");
  await page.getByRole("button", { name: "Grant", exact: true }).click();
  await expect(page.getByText("Enter the kind of object it creates.")).toBeVisible();
  await page.getByRole("textbox", { name: "What it creates" }).fill("table");
  await page.getByRole("button", { name: "Grant", exact: true }).click();
  await expect(page.getByRole("status").getByText("Granted CREATE table to Meera Kapoor.")).toBeVisible();
  const sent = sentTo(stubs, "POST", "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/grants");
  expect(sent.map((s) => s.request.postDataJSON())).toEqual([
    { object: OBJECT, grantee: id("Meera Kapoor"), verbs: ["CREATE"], kind: "table" },
  ]);
  expect(await sent[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
});

test("a grant is given with an end; MANAGE has none, and an end the row keeps is said", async ({ page }) => {
  const data = structuredClone(GRANTS);
  const answer = { json: data };
  const stubs = await open(page, `?tab=grants&object=${OBJECT}`, { [`POST ${GRANTS_API}`]: answer });
  const end = page.getByLabel("Ends (optional)");
  const give = page.getByRole("button", { name: "Grant", exact: true });
  const sent = () => sentTo(stubs, "POST", GRANTS_API).map((s) => s.request.postDataJSON());
  await expect(end).toHaveAccessibleDescription(/^Time zone UTC\. Leave empty for no end/);
  await page.getByRole("combobox", { name: "Grant to" }).selectOption(id("data-eng"));
  await page.getByRole("combobox", { name: "Verb" }).selectOption("WRITE");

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
  await expect(page.getByRole("status")).toHaveText(/^Granted WRITE to data-eng until Dec 31, 2026, 5:00\sPM\.$/);
  await expect(end).toHaveValue("");
  expect(sent()).toEqual([{ ...given, expires_at: "2026-12-31T17:00:00.000Z" }]);

  // Without an end none is sent; the row keeps the one it had, and the answer says which.
  for (const row of data.items) if (row.expires_at) row.expires_at = "2027-01-15T08:00:00Z";
  await give.click();
  await expect(page.getByRole("status")).toHaveText(/^Granted WRITE to data-eng until Jan 15, 2027, 8:00\sAM\.$/);
  expect(sent()[1]).toEqual(given);

  await end.fill("2026-12-31T17:00");
  await page.getByRole("combobox", { name: "Verb" }).selectOption("MANAGE");
  await expect(end).toHaveCount(0);
  await give.click();
  await expect(page.getByRole("status")).toHaveText("Granted MANAGE to data-eng.");
  expect(sent()[2]).toEqual({ ...given, verbs: ["MANAGE"] });
});

test("a direct grant's end is changed or taken away; a refusal says why", async ({ page }) => {
  const overrides: Overrides = {};
  const stubs = await open(page, `?tab=grants&object=${OBJECT}`, overrides);
  const dialog = page.getByRole("dialog");
  const end = dialog.getByLabel("Ends (optional)");
  const save = dialog.getByRole("button", { name: "Save" });
  const ask = () => page.getByRole("button", { name: "Change end of WRITE for data-eng" }).click();
  const sent = () => sentTo(stubs, "POST", GRANTS_API).map((s) => s.request.postDataJSON().expires_at);
  // Only the direct row has one to change.
  await expect(page.getByRole("button", { name: /^Change end/ })).toHaveCount(1);

  await ask();
  await expect(dialog).toContainText("When does WRITE for data-eng end?");
  await expect(end).toHaveValue("2026-12-31T17:00");
  await save.click();
  await expect(page.getByRole("status")).toHaveText(/^WRITE for data-eng ends Dec 31, 2026, 5:00\sPM\.$/);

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
  await expect(page.getByRole("status")).toHaveText(/^WRITE for data-eng ends Dec 5, 2026, 9:30\sAM\.$/);

  await ask();
  // Opened again, it shows the row's end, not what was typed before.
  await expect(end).toHaveValue("2026-12-31T17:00");
  await end.fill("");
  await save.click();
  await expect(page.getByRole("status")).toHaveText("WRITE for data-eng has no end now.");
  // Saved as it was, the end keeps its seconds.
  expect(sent()).toEqual(["2026-12-31T17:00:30Z", "2026-12-05T09:30:00.000Z", null]);

  overrides[`POST ${GRANTS_API}`] = { status: 409, json: ERROR("conflict") };
  await ask();
  await save.click();
  await expect(dialog).toBeHidden();
  await expect(page.getByText(/^The end of WRITE for data-eng was not changed\. /)).toBeVisible();
});

test("an end is not set on a grant that was removed, or ended, while the dialog was open", async ({ page }) => {
  const overrides: Overrides = {};
  const stubs = await open(page, `?tab=grants&object=${OBJECT}`, overrides);
  const rows = page.getByRole("region", { name: `Grants on ${NAMED}` }).getByRole("row");
  const change = page.getByRole("button", { name: "Change end of WRITE for data-eng" });
  const save = page.getByRole("dialog").getByRole("button", { name: "Save" });
  const posts = () => sentTo(stubs, "POST", GRANTS_API);

  // The list cannot be read again: nothing is written.
  await change.click();
  overrides[`GET ${GRANTS_API}`] = { status: 409, json: ERROR("conflict") };
  await save.click();
  await expect(page.getByText(/^The end of WRITE for data-eng was not changed\. /)).toBeVisible();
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
  await expect(page.getByRole("alert")).toContainText("data-eng no longer has the grant of WRITE");
  await expect(rows.nth(1)).toContainText("Ended");
  expect(posts()).toEqual([]);
  delete overrides[`GET ${GRANTS_API}`];
  await page.reload();

  await change.click();
  overrides[`GET ${GRANTS_API}`] = { json: { ...GRANTS, items: rest } };
  await save.click();
  await expect(page.getByRole("alert")).toContainText("data-eng no longer has the grant of WRITE");
  await expect(page.getByRole("dialog")).toBeHidden();
  await expect(rows).toHaveCount(3);
  await expect(rows.filter({ hasText: "data-eng" })).toHaveCount(0);
  await expect(page.getByRole("status")).toHaveCount(0);
  expect(posts()).toEqual([]);

  // The next grant takes the sentence away.
  await page.getByRole("combobox", { name: "Grant to" }).selectOption(id("data-eng"));
  await page.getByRole("button", { name: "Grant", exact: true }).click();
  await expect(page.getByRole("status")).toContainText("Granted READ to data-eng");
  await expect(page.getByText("no longer has the grant")).toHaveCount(0);
});

test("Back to another object shows that object's name and grants", async ({ page }) => {
  await open(page, `?tab=grants&object=${OBJECT}`);
  const field = page.getByRole("textbox", { name: "Object" });
  await expect(field).toHaveValue(OBJECT);
  // Another address of the same page, as a link gives it: the page stays, only its query changes.
  await page.evaluate(() => {
    const link = document.createElement("a");
    link.href = `${location.pathname}?tab=grants&object=table/main.ops.none`;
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
  await open(page, "?tab=grants&object=table/main.ops.none");
  await expect(page.getByText("There is no table main.ops.none, or you cannot see it.")).toBeVisible();
});

test("Check access says why a viewer cannot write a table, and hands the grant to Grants", async ({ page }) => {
  const stubs = await open(page, "?tab=explain");
  await page.getByRole("button", { name: "Check access" }).click();
  await expect(page.getByText("Choose who to ask about.")).toBeVisible();
  await page.getByRole("combobox", { name: "Who" }).selectOption(id("Meera Kapoor"));
  await page.getByRole("combobox", { name: "Do" }).selectOption("WRITE");
  await page.getByRole("textbox", { name: "On" }).fill(OBJECT);
  await page.getByRole("button", { name: "Check access" }).click();
  await expect(page.getByText(`No: Meera Kapoor lacks WRITE on ${NAMED}.`)).toBeVisible();
  await fitsEverywhere(page, page.getByRole("main"));
  await expect(page.getByRole("list", { name: "How it was decided" }).getByRole("listitem")).toHaveText([
    "READ on schema main.ops, through team analytics",
    `WRITE on ${NAMED} is missing`,
  ]);
  const asked = sentTo(stubs, "POST", "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain");
  expect(asked.map((s) => s.request.postDataJSON())).toEqual([
    { principal: id("Meera Kapoor"), verb: "WRITE", object: OBJECT },
  ]);
  await page.getByRole("button", { name: `Grant WRITE on ${NAMED}` }).click();
  await expect(tab(page, "Grants")).toHaveAttribute("aria-current", "page");
  await expect(page.getByRole("combobox", { name: "Grant to" })).toHaveValue(id("Meera Kapoor"));
  await expect(page.getByRole("combobox", { name: "Verb" })).toHaveValue("WRITE");
});

test("a grant that needs USE above it offers that grant, ready to give", async ({ page }) => {
  const overrides: Overrides = {};
  await open(page, `?tab=grants&object=${OBJECT}`, overrides);
  const offer = page.getByRole("button", { name: "Grant USE on schema main.ops" });
  await expect(offer).toBeVisible();
  await fitsEverywhere(page, page.getByRole("main"));
  overrides[`GET ${GRANTS_API}`] = { json: { ...GRANTS, items: [], warnings: [] } };
  await offer.click();
  await expect(page).toHaveURL(/object=schema(\/|%2F)main\.ops/);
  const object = page.getByRole("textbox", { name: "Object" });
  await expect(object).toHaveValue("schema/main.ops");
  await expect(object).toBeFocused();
  await expect(page.getByRole("combobox", { name: "Grant to" })).toHaveValue(id("data-eng"));
  await expect(page.getByRole("combobox", { name: "Verb" })).toHaveValue("USE");
});

test("a missing USE on the parent is what Check access names and grants", async ({ page }) => {
  await open(page, "?tab=explain", {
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
  await page.getByRole("button", { name: "Check access" }).click();
  await expect(page.getByText("No: Meera Kapoor lacks USE on schema main.ops.")).toBeVisible();
  await expect(page.getByRole("list", { name: "How it was decided" }).getByRole("listitem").first()).toHaveText(
    /^READ on table main\.ops\.readings, granted directly, until Dec 31, 2026, 5:00\sPM$/,
  );
  await page.getByRole("button", { name: "Grant USE on schema main.ops" }).click();
  await expect(page.getByRole("combobox", { name: "Grant to" })).toHaveValue(id("Meera Kapoor"));
  await expect(page.getByRole("combobox", { name: "Verb" })).toHaveValue("USE");
  await expect(page).toHaveURL(/object=schema(\/|%2F)main\.ops/);
});

test("a tab whose code does not load says so without reloading the page, and offers a reload", async ({ page }) => {
  const isChunk = (url: URL) => url.pathname.startsWith("/_app/immutable/") && url.pathname.endsWith(".js");
  const loaded = new Set<string>();
  let failing = false;
  let refused = 0;
  await page.route(isChunk, async (route) => {
    const path = new URL(route.request().url()).pathname;
    if (!failing) loaded.add(path);
    if (loaded.has(path)) return route.continue();
    refused++;
    return route.abort();
  });
  await open(page);
  await expect(tab(page, "Check access")).toBeVisible();
  failing = true;
  await tab(page, "Check access").click();
  await expect(page.getByRole("heading", { name: "This part of the page did not load" })).toBeVisible();
  expect(refused).toBe(1);
  failing = false;
  await page.getByRole("main").getByRole("button", { name: "Reload" }).click();
  await expect(page.getByRole("combobox", { name: "Who" })).toBeVisible();
});

test("Check access says yes with the chain, and a deactivated principal's state without a grant to add", async ({
  page,
}) => {
  await open(page, "?tab=explain");
  await page.getByRole("combobox", { name: "Who" }).selectOption(id("Meera Kapoor"));
  await page.getByRole("textbox", { name: "On" }).fill(OBJECT);
  await page.getByRole("button", { name: "Check access" }).click();
  await expect(page.getByText(`Yes: Meera Kapoor may READ on ${NAMED}.`)).toBeVisible();
  await page.unrouteAll();
  await open(page, "?tab=explain", {
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain": {
      json: { allowed: false, chain: [], state: "deactivated" },
    },
  });
  await page.getByRole("combobox", { name: "Who" }).selectOption(id("Lena Fischer"));
  await page.getByRole("textbox", { name: "On" }).fill(OBJECT);
  await page.getByRole("button", { name: "Check access" }).click();
  await expect(page.getByText("No: Lena Fischer is deactivated, so nothing is allowed.")).toBeVisible();
  await expect(page.getByRole("button", { name: /^Grant READ/ })).toHaveCount(0);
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
  // Add people sends the workspace's id; this page caches by the name its links use: both are dropped.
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
  await page.getByRole("menuitem", { name: "Admin" }).click();
  await expect(page).toHaveURL(/\/org$/);
  await page.getByRole("navigation", { name: "Admin" }).getByRole("link", { name: "People", exact: true }).click();
  await expect(page).toHaveURL(/\/org\/people$/);
  await page.getByRole("button", { name: "Add people" }).click();
  await page.getByLabel("People, one per line").fill("ana@example.com");
  await page.locator("form").getByLabel("Workspace", { exact: true }).selectOption({ label: "acme" });
  await page.getByRole("button", { name: "Add 1 person" }).click();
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
