// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// One person: when they were last here, their role in each workspace and their teams, each changed in a small window;
// what they can use and own; Give access; Rename with If-Match (a 412 says so); Suspend asks who takes over what they
// own; the resets and a new invitation show their link once; Sign out everywhere; Restore; the server's refusals; what
// an admin has not got on themself; an unknown id.
import { expect, test, type Locator, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import {
  ALL_WORKSPACES,
  ME,
  NOW,
  ONE_WORKSPACE,
  PEOPLE,
  RESET_CODE,
  stubApi,
  WORKSPACE,
  type Overrides,
} from "./stubs";
import { fitsEverywhere } from "./widths";

const ASHA = PEOPLE.items[0];
const LENA = PEOPLE.items[1];
const MEERA = PEOPLE.items[2];
const PRIYA = PEOPLE.items[3];

async function open(page: Page, id: string = PRIYA?.id ?? "", overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(`/org/people/${id}`);
  await stubs.settled();
  return stubs;
}

/** Opens the page's menu and chooses `item`. */
async function choose(page: Page, person: string, item: string) {
  await page.getByRole("button", { name: `More actions: ${person}` }).click();
  await page.getByRole("menuitem", { name: item }).click();
}

/** Presses the button of a row. */
const press = (page: Page, name: string) => page.getByRole("main").getByRole("button", { name, exact: true }).click();
const about = (page: Page) => page.getByRole("list", { name: "About this person" }).getByRole("listitem");
const part = (page: Page, name: string) => page.getByRole("region", { name, exact: true }).getByRole("listitem");
const ACME = WORKSPACE.id;

const sentTo = (stubs: Awaited<ReturnType<typeof open>>, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);

test("the page shows when the person was last here, their roles, teams, what they can use and what they own", async ({
  page,
}) => {
  await open(page, PRIYA?.id, ALL_WORKSPACES);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Priya Shah");
  await expect(page.getByText("priya.shah@example.com, needs a new sign-in")).toBeVisible();
  await expect(about(page)).toHaveText([
    /Role in acme\s*Operator, through data-eng\s*Change$/,
    /Role in samples\s*Admin, through data-eng\s*Change$/,
    /Role in beta\s*No role yet\s*Change$/,
    /Teams\s*analytics, data-eng\s*Change$/,
  ]);
  await expect(part(page, "Can use").getByRole("link", { name: "In acme" })).toHaveAttribute(
    "href",
    `/w/acme/access/${PRIYA?.id}`,
  );
  const owns = part(page, "Owns");
  await expect(owns).toHaveText([
    /nightly-stats\s*Job in acme/,
    /etl-m\s*Compute in acme/,
    // A workspace the first page of workspaces does not hold is not named.
    /archive\s*Job\s*$/,
  ]);
  await expect(owns.getByRole("link", { name: "etl-m" })).toHaveAttribute("href", "/w/acme/computes/etl-m");
  await expect(owns.getByRole("link", { name: "nightly-stats" })).toHaveAttribute("href", "/w/acme/jobs/nightly-stats");
  await expect(owns.getByRole("link", { name: "archive" })).toHaveCount(0);
  await expect(part(page, "Sign-in").getByRole("button")).toHaveText(["Sign out", "Reset", "Reset", "Suspend"]);
  await fitsEverywhere(page, page.getByRole("main"));
});

test("with one workspace no row names it", async ({ page }) => {
  await open(page, LENA?.id, ONE_WORKSPACE);
  await expect(about(page).first()).toHaveText(/^\s*Role\s*Operator: adds data and runs jobs\s*Change$/);
  await expect(page.getByRole("main")).not.toContainText("acme");
});

test("the last sign-in moves from yesterday to its date past midnight while the page is open", async ({ page }) => {
  await page.clock.install({ time: new Date(NOW) });
  const stubs = await stubApi(page, {
    [`GET /api/v1/org/people/${PRIYA?.id}`]: { json: { ...PRIYA, needs_reset: false } },
  });
  await page.goto(`/org/people/${PRIYA?.id ?? ""}`);
  await stubs.settled();
  await expect(page.getByText(/signed in yesterday at/)).toBeVisible();
  // 17:41 UTC to 00:01 the next day: the minute tick reads the new day.
  await page.clock.fastForward("06:20:00");
  await expect(page.getByText("signed in on Nov 27, 2026")).toBeVisible();
});

test("Change role makes who is no member one, then sets the role", async ({ page }) => {
  const stubs = await open(page, PRIYA?.id, {
    ...ONE_WORKSPACE,
    [`POST /api/v1/w/${ACME}/members`]: { status: 201, json: {} },
    [`PUT /api/v1/w/${ACME}/role-bindings/${PRIYA?.id}`]: { json: { roles: ["admin"] } },
  });
  await press(page, "Change role");
  const dialog = page.getByRole("dialog", { name: "Role of Priya Shah" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("Through data-eng they stay at least Operator.");
  await dialog.getByRole("radio", { name: /^Admin/ }).check();
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("status")).toHaveText("Priya Shah has a new role: Admin.");
  await expect(dialog).toHaveCount(0);
  expect(stubs.sent.filter((s) => s.method !== "GET").map((s) => [s.method, s.path, s.request.postDataJSON()])).toEqual(
    [
      ["POST", `/api/v1/w/${ACME}/members`, { principal: PRIYA?.id }],
      ["PUT", `/api/v1/w/${ACME}/role-bindings/${PRIYA?.id}`, { roles: ["admin"] }],
    ],
  );
});

test("a member's role is set without adding them again, and a refusal stays in the window", async ({ page }) => {
  const stubs = await open(page, LENA?.id, {
    ...ONE_WORKSPACE,
    [`PUT /api/v1/w/${ACME}/role-bindings/${LENA?.id}`]: { status: 403, json: ERROR("forbidden") },
  });
  await press(page, "Change role");
  const dialog = page.getByRole("dialog", { name: "Role of Lena Fischer" });
  await expect(dialog.getByRole("radio", { name: /^Operator/ })).toBeChecked();
  await dialog.getByRole("radio", { name: /^Viewer/ }).check();
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(dialog.getByRole("alert")).toBeVisible();
  expect(sentTo(stubs, "POST", `/api/v1/w/${ACME}/members`)).toHaveLength(0);
});

test("Change teams sends only what changed; a team that refuses is named and tried again alone", async ({ page }) => {
  const platform = "/api/v1/org/teams/team_01jde6x3rgf8xsrbaebxn7q36a/members";
  const left = `/api/v1/org/teams/team_01jde6x3rgf8xsrbaebxn7q36c/members/${PRIYA?.id}`;
  const overrides: Overrides = {
    [`DELETE ${left}`]: { status: 204 },
    [`POST ${platform}`]: { status: 403, json: ERROR("forbidden") },
  };
  const stubs = await open(page, PRIYA?.id, overrides);
  await press(page, "Change teams");
  const dialog = page.getByRole("dialog", { name: "Teams of Priya Shah" });
  await expect(dialog.getByRole("checkbox", { checked: true })).toHaveCount(2);
  await dialog.getByRole("checkbox", { name: "analytics" }).uncheck();
  await dialog.getByRole("checkbox", { name: "platform" }).check();
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(dialog.getByRole("alert")).toContainText("platform was not added:");
  overrides[`POST ${platform}`] = { status: 201, json: {} };
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("status")).toHaveText("The teams of Priya Shah are saved.");
  expect(sentTo(stubs, "DELETE", left)).toHaveLength(1);
  expect(sentTo(stubs, "POST", platform)).toHaveLength(2);
});

test("Give access opens with the person filled in, and asks for the data before it sends", async ({ page }) => {
  const stubs = await open(page, PRIYA?.id, ONE_WORKSPACE);
  await press(page, "Give access");
  const dialog = page.getByRole("dialog", { name: "Give access" });
  await expect(dialog.getByRole("combobox", { name: "Person, team or service account" })).toHaveValue("Priya Shah");
  await dialog.getByRole("button", { name: "Give access" }).click();
  await expect(dialog.getByText("Choose a name from the list.")).toBeVisible();
  await fitsEverywhere(page, dialog, { modal: true });
  expect(stubs.sent.filter((s) => s.method !== "GET")).toHaveLength(0);
});

test("moving Give access to another workspace keeps the person of the page and drops anybody else", async ({
  page,
}) => {
  await open(page, PRIYA?.id, ALL_WORKSPACES);
  await press(page, "Give access");
  const dialog = page.getByRole("dialog", { name: "Give access" });
  const who = dialog.getByRole("combobox", { name: "Person, team or service account" });
  const where = dialog.getByRole("combobox", { name: "Workspace" });
  // Both Asha and Priya are in these two; beta has neither.
  await expect(where.locator("option")).toHaveText(["acme", "samples"]);
  await where.selectOption("samples");
  await expect(who).toHaveValue("Priya Shah");
  await where.selectOption("acme");
  await who.fill("asha");
  await dialog.getByRole("option", { name: /^Asha/ }).click();
  await expect(who).toHaveValue(/^Asha/);
  await where.selectOption("samples");
  await expect(who).toHaveValue("Priya Shah");
});

test("Give access offers nobody that was found in another workspace", async ({ page }) => {
  await open(page, PRIYA?.id, ALL_WORKSPACES);
  await press(page, "Give access");
  const dialog = page.getByRole("dialog", { name: "Give access" });
  const who = dialog.getByRole("combobox", { name: "Person, team or service account" });
  await who.fill("asha");
  await expect(dialog.getByRole("option", { name: /^Asha/ })).toBeVisible();
  const second = Promise.withResolvers<void>();
  await page.route(/\/principals\?q=asha$/, async (route) => {
    await second.promise;
    await route.fulfill({ json: { items: [{ id: ASHA?.id, name: ASHA?.name, kind: "person" }] } });
  });
  await dialog.getByRole("combobox", { name: "Workspace" }).selectOption("samples");
  const again = page.waitForRequest(/\/principals\?q=asha$/);
  await who.fill("asha");
  await again;
  await expect(dialog.getByRole("option", { name: /^Asha/ })).toHaveCount(0);
  second.resolve();
  await expect(dialog.getByRole("option", { name: /^Asha/ })).toBeVisible();
});

test("Give access tries a failed search again in the workspace it was for", async ({ page }) => {
  await open(page, PRIYA?.id, ALL_WORKSPACES);
  const asked: string[] = [];
  const first = Promise.withResolvers<void>();
  await page.route(/\/principals\?q=asha$/, async (route) => {
    const inAcme = route.request().url().includes(`/w/${ACME}/`);
    asked.push(inAcme ? "acme" : "another");
    if (asked.length === 1) {
      await first.promise;
      await route.fulfill({ status: 500, json: ERROR("internal") });
      return;
    }
    const found = inAcme ? { id: ASHA?.id, name: ASHA?.name } : { id: LENA?.id, name: "Asha of samples" };
    await route.fulfill({ json: { items: [{ ...found, kind: "person" }] } });
  });
  await press(page, "Give access");
  const dialog = page.getByRole("dialog", { name: "Give access" });
  const who = dialog.getByRole("combobox", { name: "Person, team or service account" });
  const where = dialog.getByRole("combobox", { name: "Workspace" });
  await who.fill("asha");
  await expect.poll(() => asked.length).toBe(1);
  await where.selectOption("samples");
  first.resolve();
  await expect.poll(() => asked.length).toBe(2);
  await where.selectOption("acme");
  await who.fill("asha");
  await expect(dialog.getByRole("listbox").getByRole("option")).toHaveText([new RegExp(`^${ASHA?.name}`)]);
  expect(new Set(asked)).toEqual(new Set(["acme"]));
});

test("a name in the people list opens the person's page", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page);
  await page.goto("/org/people");
  await stubs.settled();
  await page.getByRole("link", { name: "Priya Shah" }).click();
  await expect(page).toHaveURL(`/org/people/${PRIYA?.id}`);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Priya Shah");
});

test("Rename sends the name with the version read, as a quoted ETag", async ({ page }) => {
  const stubs = await open(page);
  await choose(page, "Priya Shah", "Rename");
  const name = page.getByRole("textbox", { name: "Name" });
  await expect(name).toBeFocused();
  await name.fill("  ");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText("Enter a name.")).toBeVisible();
  await expect(name).toBeFocused();
  await name.fill("Priya S. Shah");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("status")).toHaveText("Renamed to Priya S. Shah.");
  const patch = sentTo(stubs, "PATCH", `/api/v1/org/people/${PRIYA?.id}`);
  expect(patch.map((p) => p.request.postDataJSON())).toEqual([{ name: "Priya S. Shah" }]);
  expect(await patch[0]?.request.headerValue("If-Match")).toBe('"2"');
});

test("a rename someone else's change made stale says so and reads the person again", async ({ page }) => {
  const stubs = await open(page, PRIYA?.id, {
    [`PATCH /api/v1/org/people/${PRIYA?.id}`]: { status: 412, json: ERROR("precondition_failed") },
  });
  const reads = () => sentTo(stubs, "GET", `/api/v1/org/people/${PRIYA?.id}`).length;
  const before = reads();
  await choose(page, "Priya Shah", "Rename");
  await page.getByRole("textbox", { name: "Name" }).fill("Priya S. Shah");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toContainText("Priya Shah was changed by someone else");
  await expect(page.getByRole("textbox", { name: "Name" })).toHaveValue("Priya S. Shah");
  await expect.poll(reads).toBeGreaterThan(before);
});

test("after a stale rename the next save sends the version read again, with the typed name", async ({ page }) => {
  const key = `PATCH /api/v1/org/people/${PRIYA?.id}`;
  const overrides: Overrides = { [key]: { status: 412, json: ERROR("precondition_failed") } };
  const stubs = await open(page, PRIYA?.id, overrides);
  await choose(page, "Priya Shah", "Rename");
  await page.getByRole("textbox", { name: "Name" }).fill("Priya S. Shah");
  // Someone else's rename lands while the form is open: the person now reads at version 5.
  overrides[`GET /api/v1/org/people/${PRIYA?.id}`] = { json: { ...PRIYA, name: "Priya K. Shah", version: 5 } };
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toContainText("was changed by someone else");
  delete overrides[key];
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("status")).toHaveText("Renamed to Priya S. Shah.");
  const patch = sentTo(stubs, "PATCH", `/api/v1/org/people/${PRIYA?.id}`);
  expect(await Promise.all(patch.map((p) => p.request.headerValue("If-Match")))).toEqual(['"2"', '"5"']);
  expect(patch.map((p) => p.request.postDataJSON())).toEqual([{ name: "Priya S. Shah" }, { name: "Priya S. Shah" }]);
});

test("Suspend waits for what the person owns: an unread list offers Try again, not Suspend", async ({ page }) => {
  const owned = `GET /api/v1/org/people/${PRIYA?.id}/owned`;
  const overrides: Overrides = { [owned]: { status: 500, json: ERROR("internal") } };
  await open(page, PRIYA?.id, overrides);
  await press(page, "Suspend");
  const dialog = page.getByRole("dialog", { name: "Suspend Priya Shah?" });
  await expect(dialog.getByRole("button", { name: "Suspend" })).toBeDisabled();
  await expect(dialog.getByRole("button", { name: "Try again" })).toBeVisible();
  delete overrides[owned];
  await dialog.getByRole("button", { name: "Try again" }).click();
  await expect(dialog).toContainText("3 things are owned by Priya Shah.");
  await expect(dialog.getByRole("button", { name: "Suspend" })).toBeEnabled();
});

test("Suspend asks who takes over what they own, keeping the owner by default, and sends the one chosen", async ({
  page,
}) => {
  const stubs = await open(page);
  await press(page, "Suspend");
  const dialog = page.getByRole("dialog", { name: "Suspend Priya Shah?" });
  const owner = dialog.getByRole("combobox", { name: "New owner of what they own" });
  await expect(owner).toHaveValue("");
  await expect(owner.getByRole("option")).toHaveText(["Keep Priya Shah as owner", "Asha Rao (asha@example.com)"]);
  await expect(dialog).toContainText("3 things are owned by Priya Shah.");
  await owner.selectOption({ label: "Asha Rao (asha@example.com)" });
  await dialog.getByRole("button", { name: "Suspend" }).click();
  await expect(page.getByRole("status")).toHaveText("Priya Shah is suspended.");
  const sent = sentTo(stubs, "POST", `/api/v1/org/people/${PRIYA?.id}:deactivate`);
  expect(sent.map((s) => s.request.postDataJSON())).toEqual([{ reassign_to: ASHA?.id }]);
});

test("a new owner who is not in every owning workspace is said in the page's words, naming the workspaces", async ({
  page,
}) => {
  const deactivate = `POST /api/v1/org/people/${PRIYA?.id}:deactivate`;
  // One id the first page of workspaces holds (its name shown), one it does not (its id shown).
  await open(page, PRIYA?.id, {
    [deactivate]: {
      status: 409,
      json: ERROR("reassign_not_member", { workspaces: ["ws_01jde6x3rgf8xsrbaebxn7q37c", "ws_unknown"] }),
    },
  });
  await press(page, "Suspend");
  const dialog = page.getByRole("dialog", { name: "Suspend Priya Shah?" });
  await dialog
    .getByRole("combobox", { name: "New owner of what they own" })
    .selectOption({ label: "Asha Rao (asha@example.com)" });
  await dialog.getByRole("button", { name: "Suspend" }).click();
  await expect(page.getByRole("alert")).toHaveText(
    "Priya Shah is not suspended. Asha Rao is not a member of beta, ws_unknown. Add them there, or choose someone else.",
  );
});

test("Reset sign-in asks first and shows the reset link once", async ({ page }) => {
  const stubs = await open(page);
  await press(page, "Reset sign-in");
  const dialog = page.getByRole("dialog", { name: "Reset sign-in for Priya Shah?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("Priya Shah is signed out everywhere, and their tokens stop");
  await dialog.getByRole("button", { name: "Reset" }).click();
  await expect(page.getByRole("textbox", { name: "Reset link for Priya Shah" })).toHaveValue(RESET_CODE.url);
  await expect(
    page.getByText("The link works once, until November 29 at 5:41 PM. It is shown only now."),
  ).toBeVisible();
  const sent = sentTo(stubs, "POST", `/api/v1/org/people/${PRIYA?.id}:reset-credentials`);
  expect(sent).toHaveLength(1);
  expect(await sent[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
  expect(sent[0]?.request.postData()).toBeNull();
  await page.getByRole("button", { name: "Done" }).click();
  await expect(page.getByRole("textbox", { name: "Reset link for Priya Shah" })).toHaveCount(0);
});

test("a reset the identity provider owns is said in the page's words", async ({ page }) => {
  await open(page, PRIYA?.id, {
    [`POST /api/v1/org/people/${PRIYA?.id}:reset-credentials`]: { status: 409, json: ERROR("reset_oidc_only") },
  });
  await press(page, "Reset sign-in");
  await page.getByRole("dialog").getByRole("button", { name: "Reset" }).click();
  await expect(page.getByRole("alert")).toHaveText(/^Priya Shah signs in with single sign-on/);
});

test("Reset second step asks first, says what stays, and shows the reset link once", async ({ page }) => {
  const stubs = await open(page);
  await press(page, "Reset second step");
  const dialog = page.getByRole("dialog", { name: "Reset the second step for Priya Shah?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("The password and the tokens stay");
  await dialog.getByRole("button", { name: "Reset" }).click();
  await expect(page.getByRole("textbox", { name: "Reset link for Priya Shah" })).toHaveValue(RESET_CODE.url);
  const sent = sentTo(stubs, "POST", `/api/v1/org/people/${PRIYA?.id}:reset-second-step`);
  expect(sent).toHaveLength(1);
  expect(await sent[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
  expect(sent[0]?.request.postData()).toBeNull();
  expect(sentTo(stubs, "POST", `/api/v1/org/people/${PRIYA?.id}:reset-credentials`)).toHaveLength(0);
});

test("a second step of someone without a password is not reset alone, and the page says what to use", async ({
  page,
}) => {
  await open(page, PRIYA?.id, {
    [`POST /api/v1/org/people/${PRIYA?.id}:reset-second-step`]: { status: 409, json: ERROR("reset_no_password") },
  });
  await press(page, "Reset second step");
  await page.getByRole("dialog").getByRole("button", { name: "Reset" }).click();
  await expect(page.getByRole("alert")).toHaveText(
    /^Priya Shah has no password to keep.* Use Reset sign-in instead\.$/,
  );
});

test("Sign out everywhere asks first and ends their sessions and tokens", async ({ page }) => {
  const stubs = await open(page);
  await press(page, "Sign out");
  const dialog = page.getByRole("dialog", { name: "Sign Priya Shah out everywhere?" });
  await dialog.getByRole("button", { name: "Sign out everywhere" }).click();
  await expect(page.getByRole("status")).toHaveText("Priya Shah is signed out everywhere.");
  const sent = sentTo(stubs, "POST", `/api/v1/org/people/${PRIYA?.id}/sessions:revoke-all`);
  expect(sent).toHaveLength(1);
  expect(await sent[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
  expect(sent[0]?.request.postData()).toBeNull();
});

test("on their own page an admin can rename themself, and finds their sign-in in their account", async ({ page }) => {
  await open(page, ASHA?.id);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Asha Rao (you)");
  await expect(about(page).first()).toHaveText(/Role in acme\s*Admin: manages people and settings/);
  await expect(part(page, "Sign-in").getByRole("button")).toHaveCount(0);
  await expect(part(page, "Sign-in").getByRole("link")).toHaveAttribute("href", "/me");
  await expect(page.getByRole("button", { name: "Give access" })).toHaveCount(0);
  await expect(page.getByRole("region", { name: "Owns" })).toHaveCount(0);
  await page.getByRole("button", { name: "More actions: Asha Rao" }).click();
  await expect(page.getByRole("menuitem")).toHaveText(["Rename"]);
});

test("an invited person gets a new link, shown once, and no reset", async ({ page }) => {
  const stubs = await open(page, MEERA?.id);
  await expect(page.getByText("meera.kapoor@example.com, invited")).toBeVisible();
  await expect(part(page, "Sign-in").getByRole("button")).toHaveText(["New link", "Suspend"]);
  await press(page, "New link");
  const dialog = page.getByRole("dialog", { name: "Invitation ready" });
  await expect(dialog).toContainText("The earlier link no longer works");
  await expect(dialog.getByRole("textbox", { name: "Invitation link for Meera Kapoor" })).toHaveValue(
    "https://console.example.com/invite/inv-again",
  );
  const sent = sentTo(stubs, "POST", `/api/v1/org/people/${MEERA?.id}:reinvite`);
  expect(sent).toHaveLength(1);
  expect(sent[0]?.request.headers()["idempotency-key"]).toMatch(/^[0-9a-f-]{36}$/);
  await dialog.getByRole("button", { name: "Done" }).click();
  await expect(dialog).toHaveCount(0);
});

test("a suspended person is restored with one click", async ({ page }) => {
  const stubs = await open(page, LENA?.id);
  await expect(page.getByRole("button", { name: "Give access" })).toHaveCount(0);
  await expect(part(page, "Sign-in").last()).toContainText("Lena Fischer cannot sign in");
  // Nothing else about signing in is of use before that.
  await expect(part(page, "Sign-in")).toHaveCount(1);
  await press(page, "Restore");
  await expect(page.getByRole("status")).toHaveText("Lena Fischer is active again.");
  expect(sentTo(stubs, "POST", `/api/v1/org/people/${LENA?.id}:reactivate`)).toHaveLength(1);
});

test("Suspend without a new owner moves nothing they own", async ({ page }) => {
  const stubs = await open(page);
  await press(page, "Suspend");
  const dialog = page.getByRole("dialog", { name: "Suspend Priya Shah?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("Jobs keep running either way.");
  await dialog.getByRole("button", { name: "Suspend" }).click();
  await expect(page.getByRole("status")).toHaveText("Priya Shah is suspended.");
  const sent = sentTo(stubs, "POST", `/api/v1/org/people/${PRIYA?.id}:deactivate`);
  expect(sent.map((s) => s.request.postDataJSON())).toEqual([{}]);
});

test("the server's own refusals are said in the page's words", async ({ page }) => {
  await open(page, MEERA?.id, {
    [`POST /api/v1/org/people/${MEERA?.id}:reinvite`]: { status: 409, json: ERROR("person_not_pending") },
    [`POST /api/v1/org/people/${MEERA?.id}:deactivate`]: { status: 409, json: ERROR("last_admin") },
  });
  await press(page, "New link");
  await expect(page.getByRole("alert")).toHaveText(
    "Meera Kapoor has already accepted the invitation, so there is nothing to resend.",
  );
  await press(page, "Suspend");
  await page.getByRole("dialog", { name: "Suspend Meera Kapoor?" }).getByRole("button", { name: "Suspend" }).click();
  await expect(page.getByRole("alert")).toHaveText(
    "Meera Kapoor is the organization's last admin. Make someone else an admin first.",
  );
});

test("an unknown person says so and links back to the list", async ({ page }) => {
  await open(page, "usr_nobody");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("No such person");
  await expect(page.getByRole("link", { name: "Back to People" })).toHaveAttribute("href", "/org/people");
});

test("a new link that answers after its page went to another person is shown with the person it is for", async ({
  page,
}) => {
  const stubs = await open(page);
  const path = `/api/v1/org/people/${MEERA?.id}:reinvite`;
  let release = () => {};
  const held = new Promise<void>((r) => (release = r));
  await page.route(`**${path}`, async (route) => {
    await held;
    await route.fallback();
  });
  await page.getByRole("link", { name: "People" }).first().click();
  await page.getByRole("link", { name: "Meera Kapoor" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Meera Kapoor");
  const asked = page.waitForRequest((r) => r.method() === "POST" && r.url().endsWith(":reinvite"));
  await press(page, "New link");
  await asked;
  // Straight to the other's page, which is cached: the same page instance, without the list between.
  await page.evaluate(() => history.go(-2));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Priya Shah");
  release();
  const dialog = page.getByRole("dialog", { name: "Invitation ready" });
  await expect(dialog).toContainText("meera.kapoor@example.com");
  await expect(dialog).not.toContainText("priya.shah@example.com");
  await expect(dialog.getByRole("textbox", { name: "Invitation link for Meera Kapoor" })).toHaveValue(
    "https://console.example.com/invite/inv-again",
  );
  expect(sentTo(stubs, "POST", path)).toHaveLength(1);
});

test("an action that fails after its page went to another person names the person it was for", async ({ page }) => {
  const path = `/api/v1/org/people/${MEERA?.id}:reinvite`;
  await open(page, PRIYA?.id, { [`POST ${path}`]: { status: 403, json: ERROR("forbidden") } });
  const held = Promise.withResolvers<void>();
  await page.route(`**${path}`, async (route) => {
    await held.promise;
    await route.fallback();
  });
  await page.getByRole("link", { name: "People" }).first().click();
  await page.getByRole("link", { name: "Meera Kapoor" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Meera Kapoor");
  const asked = page.waitForRequest((r) => r.method() === "POST" && r.url().endsWith(":reinvite"));
  await press(page, "New link");
  await asked;
  await page.evaluate(() => history.go(-2));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Priya Shah");
  held.resolve();
  const alert = page.getByRole("main").getByRole("alert");
  await expect(alert).toContainText("Meera Kapoor");
  await expect(alert).not.toContainText("Priya Shah");
});

test("a rename that answers after its page went to another person leaves that person's page and form alone", async ({
  page,
}) => {
  const stubs = await open(page, MEERA?.id);
  const path = `/api/v1/org/people/${PRIYA?.id}`;
  let release = () => {};
  const held = new Promise<void>((r) => (release = r));
  await page.route(`**${path}`, async (route) => {
    if (route.request().method() !== "PATCH") return route.fallback();
    await held;
    await route.fallback();
  });
  await page.getByRole("link", { name: "People" }).first().click();
  await page.getByRole("link", { name: "Priya Shah" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Priya Shah");
  await choose(page, "Priya Shah", "Rename");
  await page.getByRole("textbox", { name: "Name" }).fill("Priya S. Shah");
  const renaming = page.waitForRequest((r) => r.method() === "PATCH");
  await page.getByRole("button", { name: "Save" }).click();
  await renaming;
  // Straight to the other's page, which is cached: the same page instance, without the list between.
  await page.evaluate(() => history.go(-2));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Meera Kapoor");
  await choose(page, "Meera Kapoor", "Rename");
  const name = page.getByRole("textbox", { name: "Name" });
  await name.fill("Meera K.");
  release();
  await expect.poll(() => sentTo(stubs, "PATCH", path).length).toBe(1);
  await stubs.settled();
  await expect(name).toHaveValue("Meera K.");
  await expect(page.getByText("Renamed to Priya S. Shah.")).toHaveCount(0);
});

test("a stale rename refused after its page went to another person says nothing on that person's form", async ({
  page,
}) => {
  const path = `/api/v1/org/people/${PRIYA?.id}`;
  const stubs = await open(page, MEERA?.id, { [`PATCH ${path}`]: { status: 412, json: ERROR("precondition_failed") } });
  let release = () => {};
  const held = new Promise<void>((r) => (release = r));
  await page.route(`**${path}`, async (route) => {
    if (route.request().method() !== "PATCH") return route.fallback();
    await held;
    await route.fallback();
  });
  await page.getByRole("link", { name: "People" }).first().click();
  await page.getByRole("link", { name: "Priya Shah" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Priya Shah");
  await choose(page, "Priya Shah", "Rename");
  await page.getByRole("textbox", { name: "Name" }).fill("Priya S. Shah");
  await page.getByRole("button", { name: "Save" }).click();
  await page.evaluate(() => history.go(-2));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Meera Kapoor");
  await choose(page, "Meera Kapoor", "Rename");
  // onSettled reads the open page's holder again; the 412's onError has run before it.
  const reads = () => sentTo(stubs, "GET", `/api/v1/org/people/${MEERA?.id}`).length;
  const before = reads();
  release();
  await expect.poll(reads).toBeGreaterThan(before);
  await expect(page.getByRole("textbox", { name: "Name" })).toHaveValue("Meera Kapoor");
  await expect(page.getByRole("alert")).toHaveCount(0);
});

const LINK_FOR = `/api/v1/org/people/${PRIYA?.id ?? ""}:reset-credentials`;
/** The next answer of `GET /me` is about another administrator; the tab comes back to the front. */
async function anotherSignsIn(page: Page, overrides: Overrides) {
  overrides["GET /api/v1/me"] = { json: { ...ME, id: "usr_01jde6x3rgf8xsrbaebxn7q35b", name: "Omar Haddad" } };
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
}

test("a one-use link does not stay for another person who signs in in this browser", async ({ page }) => {
  const overrides: Overrides = { [`POST ${LINK_FOR}`]: { json: RESET_CODE } };
  await open(page, PRIYA?.id, overrides);
  await press(page, "Reset sign-in");
  await page.getByRole("dialog").getByRole("button", { name: "Reset", exact: true }).click();
  const link = page.getByRole("textbox", { name: "Reset link for Priya Shah" });
  await expect(link).toHaveValue(RESET_CODE.url);
  await anotherSignsIn(page, overrides);
  await expect(page.getByRole("button", { name: /^Signed in as Omar Haddad/ })).toBeVisible();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Priya Shah");
  await expect(link).toHaveCount(0);
});

test("a typed mail password does not stay for another person who signs in in this browser", async ({ page }) => {
  const overrides: Overrides = {};
  const stubs = await stubApi(page, overrides);
  await page.goto("/org/mail");
  await stubs.settled();
  const password = page.getByLabel("Password", { exact: true });
  await password.fill("not-a-real-password");
  await anotherSignsIn(page, overrides);
  await expect(page.getByRole("button", { name: /^Signed in as Omar Haddad/ })).toBeVisible();
  await expect(password).toHaveValue("");
});

/** The cover over the whole window while it is not known who is signed in. */
const cover = (page: Page) => page.getByRole("dialog", { name: "Loading" });
/** What a click or a look at the middle of `what` meets. */
const metAt = (what: Locator) =>
  what.evaluate((el) => {
    const { x, y, width, height } = el.getBoundingClientRect();
    return document
      .elementFromPoint(x + width / 2, y + height / 2)
      ?.closest("dialog")
      ?.getAttribute("aria-label");
  });

test("without an answer to who is signed in, a one-use link stays covered; for the same person it is there again", async ({
  page,
}) => {
  const overrides: Overrides = { [`POST ${LINK_FOR}`]: { json: RESET_CODE } };
  await open(page, PRIYA?.id, overrides);
  await press(page, "Reset sign-in");
  await page.getByRole("dialog").getByRole("button", { name: "Reset", exact: true }).click();
  const link = page.getByRole("textbox", { name: "Reset link for Priya Shah" });
  await expect(link).toHaveValue(RESET_CODE.url);
  await link.focus();
  overrides["GET /api/v1/me"] = { status: 503, json: ERROR("unavailable") };
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  const again = cover(page).getByRole("button", { name: "Try again" });
  await expect(again).toBeVisible({ timeout: 15_000 });
  expect(await metAt(link)).toBe("Loading");
  // Neither Escape nor Tab gets past it.
  await page.keyboard.press("Escape");
  await page.keyboard.press("Escape");
  await expect(again).toBeVisible();
  await page.keyboard.press("Tab");
  await expect(link).not.toBeFocused();
  await fitsEverywhere(page, cover(page));
  overrides["GET /api/v1/me"] = { json: ME };
  await again.click();
  await expect(cover(page)).toHaveCount(0);
  await expect(link).toHaveValue(RESET_CODE.url);
  await expect(link).toBeFocused();
});

test("a one-use link that arrives while the page is covered opens under the cover", async ({ page }) => {
  const overrides: Overrides = { [`POST ${LINK_FOR}`]: { json: RESET_CODE } };
  await open(page, PRIYA?.id, overrides);
  let answer = () => {};
  const held = new Promise<void>((done) => (answer = done));
  await page.route(`**${LINK_FOR}`, async (route) => {
    await held;
    await route.fallback();
  });
  await press(page, "Reset sign-in");
  await page.getByRole("dialog").getByRole("button", { name: "Reset", exact: true }).click();
  overrides["GET /api/v1/me"] = { status: 503, json: ERROR("unavailable") };
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  const again = cover(page).getByRole("button", { name: "Try again" });
  await expect(again).toBeVisible({ timeout: 15_000 });
  answer();
  const link = page.getByRole("textbox", { name: "Reset link for Priya Shah" });
  await expect(link).toBeAttached();
  expect(await metAt(link)).toBe("Loading");
  await page.keyboard.press("Tab");
  await expect(link).not.toBeFocused();
  overrides["GET /api/v1/me"] = { json: ME };
  await again.click();
  await expect(cover(page)).toHaveCount(0);
  await expect(link).toHaveValue(RESET_CODE.url);
  expect(await page.evaluate(() => document.activeElement?.closest("dialog") !== null)).toBe(true);
});

test("someone who is no administrator any more does not get the page back", async ({ page }) => {
  const overrides: Overrides = {};
  await open(page, PRIYA?.id, overrides);
  overrides["GET /api/v1/me"] = { json: { ...ME, organization_admin: false } };
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await expect(page.getByRole("heading", { level: 1, name: "Priya Shah" })).toHaveCount(0);
  await expect(cover(page)).toHaveCount(0);
  await expect(page.getByText("Priya Shah")).toHaveCount(0);
  await expect(page.locator("main")).toBeVisible();
});

test("a sign-out in another tab covers a typed password before the server has said who is there now", async ({
  context,
  page,
}) => {
  const overrides: Overrides = {};
  const stubs = await stubApi(page, overrides);
  await page.goto("/org/mail");
  await stubs.settled();
  const password = page.getByLabel("Password", { exact: true });
  await password.fill("not-a-real-password");
  let answer = () => {};
  const held = new Promise<void>((done) => (answer = done));
  await page.route("**/api/v1/me", async (route) => {
    await held;
    await route.fallback();
  });

  const other = await context.newPage();
  const there = await stubApi(other);
  await other.goto("/w/acme");
  await there.settled();
  await other.getByRole("button", { name: /^Signed in as/ }).click();
  await other.getByRole("menuitem", { name: "Sign out", exact: true }).click();
  await expect(other).toHaveURL(/\/login$/);

  await expect(cover(page)).toBeVisible();
  expect(await metAt(password)).toBe("Loading");
  overrides["GET /api/v1/me"] = { json: { ...ME, id: "usr_01jde6x3rgf8xsrbaebxn7q35b", name: "Omar Haddad" } };
  answer();
  await expect(page.getByRole("button", { name: /^Signed in as Omar Haddad/ })).toBeVisible();
  await expect(password).toHaveValue("");
});
