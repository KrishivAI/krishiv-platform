// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// One person: the head with state, email, when added and the last sign-in; teams, direct workspace roles and what
// they own; Rename with If-Match (a 412 says so); Suspend asks who takes over what they own; Reset sign-in
// and Reset second step show their link once; Sign out everywhere; the actions an admin has not got on themself; an unknown id.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { NOW, PEOPLE, RESET_CODE, stubApi, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const ASHA = PEOPLE.items[0];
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

const tab = (page: Page, name: string) =>
  page.getByRole("navigation", { name: "Workspaces, teams and owned things" }).getByRole("link", { name }).click();

const sentTo = (stubs: Awaited<ReturnType<typeof open>>, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);

test("the page shows the person's state, email, dates, teams, workspaces and what they own", async ({ page }) => {
  await open(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Priya Shah");
  const meta = page.getByRole("group", { name: "About this person" });
  await expect(page.getByText("Active", { exact: true })).toBeVisible();
  await expect(page.getByText("Needs a new sign-in", { exact: true })).toBeVisible();
  await expect(meta).toContainText("priya.shah@example.com");
  await expect(meta).toContainText(/Added\s*Oct 3, 2026/);
  await expect(meta).toContainText(/Last sign-in\s*Yesterday/);
  await expect(page.getByText("Not a member of any workspace in their own right.")).toBeVisible();
  await tab(page, "Teams");
  await expect(page.getByRole("list", { name: "Teams of Priya Shah" }).getByRole("listitem")).toHaveText([
    "analytics",
    "data-eng",
  ]);
  await tab(page, "Owned");
  await expect(page).toHaveURL(/[?]tab=owned$/);
  await expect(page.getByText("3 things")).toBeVisible();
  const rows = page.getByRole("region", { name: "Owned by Priya Shah" }).getByRole("row");
  await expect(rows.nth(1).getByRole("cell")).toHaveText(["nightly-stats", "Job", "acme"]);
  await expect(rows.nth(2).getByRole("cell")).toHaveText(["etl-m", "Compute", "acme"]);
  await expect(rows.nth(2).getByRole("link", { name: "etl-m" })).toHaveAttribute("href", "/w/acme/computes/etl-m");
  // A workspace the first page of workspaces does not hold shows its id.
  await expect(rows.nth(3).getByRole("cell")).toHaveText(["archive", "Job", "ws_01jde6x3rgf8xsrbaebxn7q39z"]);
});

test("the last sign-in moves from Yesterday to its date past midnight while the page is open", async ({ page }) => {
  await page.clock.install({ time: new Date(NOW) });
  const stubs = await stubApi(page);
  await page.goto(`/org/people/${PRIYA?.id ?? ""}`);
  await stubs.settled();
  const meta = page.getByRole("group", { name: "About this person" });
  await expect(meta).toContainText(/Last sign-in\s*Yesterday/);
  // 17:41 UTC to 00:01 the next day: the minute tick reads the new day.
  await page.clock.fastForward("06:20:00");
  await expect(meta).toContainText(/Last sign-in\s*Nov 27, 2026/);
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
  await choose(page, "Priya Shah", "Suspend");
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
  await choose(page, "Priya Shah", "Suspend");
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
  await choose(page, "Priya Shah", "Suspend");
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
  await choose(page, "Priya Shah", "Reset sign-in");
  const dialog = page.getByRole("dialog", { name: "Reset sign-in for Priya Shah?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("every session and token of theirs ends");
  await dialog.getByRole("button", { name: "Reset sign-in" }).click();
  await expect(page.getByRole("textbox", { name: "Reset link for Priya Shah" })).toHaveValue(RESET_CODE.url);
  await expect(page.getByText("The link works once, until Dec 8, 2026.")).toBeVisible();
  const sent = sentTo(stubs, "POST", `/api/v1/org/people/${PRIYA?.id}:reset-credentials`);
  expect(sent).toHaveLength(1);
  expect(await sent[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
  await page.getByRole("button", { name: "Done" }).click();
  await expect(page.getByRole("textbox", { name: "Reset link for Priya Shah" })).toHaveCount(0);
});

test("a reset the identity provider owns is said in the page's words", async ({ page }) => {
  await open(page, PRIYA?.id, {
    [`POST /api/v1/org/people/${PRIYA?.id}:reset-credentials`]: { status: 409, json: ERROR("reset_oidc_only") },
  });
  await choose(page, "Priya Shah", "Reset sign-in");
  await page.getByRole("dialog").getByRole("button", { name: "Reset sign-in" }).click();
  await expect(page.getByRole("alert")).toHaveText(/^Priya Shah signs in with single sign-on/);
});

test("Reset second step asks first, says what stays, and shows the reset link once", async ({ page }) => {
  const stubs = await open(page);
  await choose(page, "Priya Shah", "Reset second step");
  const dialog = page.getByRole("dialog", { name: "Reset the second step for Priya Shah?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("Their password stays, and their API tokens keep working");
  await dialog.getByRole("button", { name: "Reset second step" }).click();
  await expect(page.getByText("Second step reset for Priya Shah. Copy their link now.")).toBeVisible();
  await expect(page.getByRole("textbox", { name: "Reset link for Priya Shah" })).toHaveValue(RESET_CODE.url);
  const sent = sentTo(stubs, "POST", `/api/v1/org/people/${PRIYA?.id}:reset-second-step`);
  expect(sent).toHaveLength(1);
  expect(await sent[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
  expect(sentTo(stubs, "POST", `/api/v1/org/people/${PRIYA?.id}:reset-credentials`)).toHaveLength(0);
});

test("a second step of someone without a password is not reset alone, and the page says what to use", async ({
  page,
}) => {
  await open(page, PRIYA?.id, {
    [`POST /api/v1/org/people/${PRIYA?.id}:reset-second-step`]: { status: 409, json: ERROR("reset_no_password") },
  });
  await choose(page, "Priya Shah", "Reset second step");
  await page.getByRole("dialog").getByRole("button", { name: "Reset second step" }).click();
  await expect(page.getByRole("alert")).toHaveText(
    /^Priya Shah has no password to keep.* Use Reset sign-in instead\.$/,
  );
});

test("Sign out everywhere asks first and ends their sessions and tokens", async ({ page }) => {
  const stubs = await open(page);
  await choose(page, "Priya Shah", "Sign out everywhere");
  const dialog = page.getByRole("dialog", { name: "Sign Priya Shah out everywhere?" });
  await dialog.getByRole("button", { name: "Sign out everywhere" }).click();
  await expect(page.getByRole("status")).toHaveText("Priya Shah is signed out everywhere.");
  const sent = sentTo(stubs, "POST", `/api/v1/org/people/${PRIYA?.id}/sessions:revoke-all`);
  expect(sent).toHaveLength(1);
  expect(await sent[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
});

test("on their own page an admin can rename themself but not suspend, reset or sign themself out", async ({ page }) => {
  await open(page, ASHA?.id);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Asha Rao (you)");
  await expect(page.getByRole("list", { name: "Workspaces of Asha Rao" })).toContainText("acme: Admin");
  await page.getByRole("button", { name: "More actions: Asha Rao" }).click();
  await expect(page.getByRole("menuitem")).toHaveText(["Rename"]);
  await page.keyboard.press("Escape");
  await tab(page, "Owned");
  await expect(page.getByText("Owns nothing.")).toBeVisible();
});

test("an invited person gets Resend, with the new link once, and no Reset sign-in", async ({ page }) => {
  await open(page, MEERA?.id);
  await page.getByRole("button", { name: "More actions: Meera Kapoor" }).click();
  await expect(page.getByRole("menuitem")).toHaveText(["Rename", "Sign out everywhere", "Suspend"]);
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: "Resend" }).click();
  await expect(page.getByRole("textbox", { name: /Meera Kapoor/ })).toHaveValue(
    "https://console.example.com/invite/inv-again",
  );
});

test("an unknown person says so and links back to the list", async ({ page }) => {
  await open(page, "usr_nobody");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("No such person");
  await expect(page.getByRole("link", { name: "Back to People" })).toHaveAttribute("href", "/org/people");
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
