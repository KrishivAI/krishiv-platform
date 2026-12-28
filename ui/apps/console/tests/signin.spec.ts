// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's sign-in settings: what is set, saving only what changed with `If-Match`, a `412`, the refusal
// that keeps an admin's way in; providers added, edited, tested, turned off and deleted; no access for anyone who is
// not an organization admin.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { ME, nextPoll, NOW, ORG_SETTINGS, PROVIDERS, runningClock, stubApi, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const SETTINGS_PATH = "/api/v1/org/settings/";
const PROVIDERS_PATH = "/api/v1/org/oidc-providers";
const OKTA = PROVIDERS.items[0];
const OKTA_PATH = `${PROVIDERS_PATH}/${OKTA?.id}`;
const IDLE = "A console session ends when not used for";
const TOKEN = "Longest token lifetime (days)";

async function open(page: Page, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto("/org/sign-in");
  await stubs.settled();
  return stubs;
}
const sentTo = (stubs: Awaited<ReturnType<typeof open>>, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path.startsWith(path));
const idle = (page: Page) => page.getByRole("combobox", { name: IDLE });
const field = (page: Page, name: string) => page.getByRole("textbox", { name });
/** One of the actions in a provider's menu. */
async function act(page: Page, name: string, action: string) {
  await page.getByRole("button", { name: `More actions: ${name}` }).click();
  await page.getByRole("menuitem", { name: action }).click();
}
const save = (page: Page) => page.getByRole("button", { name: "Save changes" }).click();

test("the settings and providers read as they are, and nothing is to save", async ({ page }) => {
  await open(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Sign-in");
  await expect(page.getByRole("radio", { name: "Password and a second step" })).toBeChecked();
  await expect(idle(page)).toHaveValue("720");
  await expect(field(page, TOKEN)).toHaveValue("90");
  await expect(page.getByRole("button", { name: "Save changes" })).toHaveCount(0);
  const rows = page.getByRole("region", { name: "Identity providers" }).getByRole("row");
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(1)).toContainText("Google");
  await expect(rows.nth(1).getByRole("cell").nth(1)).toHaveText("Off");
  await expect(rows.nth(2)).toContainText("https://acme.okta.com");
  await expect(rows.nth(2).getByRole("cell").nth(1)).toHaveText("On");
});

test("an admin changes the idle time: only that is sent, on its version", async ({ page }) => {
  const stubs = await open(page);
  await idle(page).selectOption({ label: "1 hour" });
  await save(page);
  await expect(page.getByRole("status").getByText("Saved.")).toBeVisible();
  await expect(page.getByRole("status").filter({ hasText: "Saved." })).toBeFocused();
  const puts = sentTo(stubs, "PUT", SETTINGS_PATH);
  expect(puts.map((s) => [s.path.slice(SETTINGS_PATH.length), s.request.postDataJSON()])).toEqual([
    ["session.idle_minutes", { value: 60 }],
  ]);
  expect(await puts[0]?.request.headerValue("If-Match")).toBe('"0"');
});

test("a number outside its range is said at its field, and nothing is sent", async ({ page }) => {
  const stubs = await open(page);
  await field(page, TOKEN).fill("366");
  await save(page);
  await expect(page.getByText("Enter a whole number from 1 to 365.")).toBeVisible();
  await expect(field(page, TOKEN)).toBeFocused();
  expect(sentTo(stubs, "PUT", SETTINGS_PATH)).toHaveLength(0);
  await page.getByRole("button", { name: "Discard" }).click();
  await expect(field(page, TOKEN)).toHaveValue("90");
  await expect(field(page, TOKEN)).toBeFocused();
  await expect(page.getByRole("button", { name: "Save changes" })).toHaveCount(0);
});

test("an idle time set elsewhere stays among the choices, in words", async ({ page }) => {
  await open(page, {
    [`GET ${SETTINGS_PATH}session.idle_minutes`]: { json: { ...ORG_SETTINGS["session.idle_minutes"], value: 45 } },
  });
  await expect(idle(page)).toHaveValue("45");
  await expect(idle(page).getByRole("option")).toHaveText([
    "45 minutes",
    "1 hour",
    "8 hours",
    "12 hours",
    "1 day",
    "7 days",
  ]);
});

test("a way to sign in that would lock an admin out is refused and said, and the other change is kept", async ({
  page,
}) => {
  const stubs = await open(page, {
    [`PUT ${SETTINGS_PATH}sign_in.methods`]: { status: 409, json: ERROR("admins_would_lose_access") },
  });
  await page.getByRole("radio", { name: "Passkey only" }).check();
  await expect(page.getByText("Every organization admin needs a passkey first.", { exact: true })).toBeVisible();
  await field(page, TOKEN).fill("30");
  await save(page);
  await expect(page.getByText("an organization admin would have no way to sign in.")).toBeVisible();
  await expect(page.getByRole("radio", { name: "Passkey only" })).toBeFocused();
  await expect(page.getByText("Unsaved changes: 1")).toBeVisible();
  expect(sentTo(stubs, "PUT", SETTINGS_PATH).map((s) => s.request.postDataJSON())).toEqual([
    { value: "passkey_only" },
    { value: 30 },
  ]);
});

test("a setting another admin changed is named with their value, and a second Save replaces it", async ({ page }) => {
  const path = `${SETTINGS_PATH}token.max_days`;
  const overrides: Overrides = {};
  const stubs = await open(page, overrides);
  await field(page, TOKEN).fill("30");
  overrides[`PUT ${path}`] = { status: 412, json: ERROR("conflict") };
  overrides[`GET ${path}`] = { json: { ...ORG_SETTINGS["token.max_days"], value: 60, version: 4 } };
  await save(page);
  await expect(page.getByText("Someone else changed this to 60 while you were here.")).toBeVisible();
  await expect(field(page, TOKEN)).toHaveValue("30");
  delete overrides[`PUT ${path}`];
  await save(page);
  await expect(page.getByRole("status").getByText("Saved.")).toBeVisible();
  const puts = sentTo(stubs, "PUT", path);
  expect(await Promise.all(puts.map((s) => s.request.headerValue("If-Match")))).toEqual(['"3"', '"4"']);
});

const STEPS_PATH = `${SETTINGS_PATH}sign_in.second_steps`;
const steps = (page: Page) => page.getByRole("group", { name: "Second steps" });
const step = (page: Page, name: string) => steps(page).getByRole("checkbox", { name });

test("the second steps show what is allowed, and leaving one out sends the rest in order", async ({ page }) => {
  const stubs = await open(page);
  for (const name of ["Passkey", "Authenticator app", "Recovery codes"]) await expect(step(page, name)).toBeChecked();
  await fitsEverywhere(page, steps(page));
  await step(page, "Passkey").uncheck();
  await step(page, "Authenticator app").uncheck();
  await step(page, "Passkey").check();
  await save(page);
  await expect(page.getByRole("status").getByText("Saved.")).toBeVisible();
  const puts = sentTo(stubs, "PUT", SETTINGS_PATH);
  expect(puts.map((s) => [s.path, s.request.postDataJSON()])).toEqual([
    [STEPS_PATH, { value: ["passkey", "recovery"] }],
  ]);
  expect(await puts[0]?.request.headerValue("If-Match")).toBe('"0"');
});

test("recovery codes alone are refused at the second steps, and nothing is sent", async ({ page }) => {
  const stubs = await open(page);
  await step(page, "Passkey").uncheck();
  await step(page, "Authenticator app").uncheck();
  await save(page);
  await expect(
    page.getByText("Choose a passkey, an authenticator app or both. Recovery codes alone are not enough."),
  ).toBeVisible();
  await expect(step(page, "Passkey")).toBeFocused();
  expect(sentTo(stubs, "PUT", SETTINGS_PATH)).toHaveLength(0);
});

test("the second steps go with a password: another way hides them and drops their change", async ({ page }) => {
  const stubs = await open(page);
  await step(page, "Authenticator app").uncheck();
  await page.getByRole("radio", { name: "Passkey only" }).check();
  await expect(steps(page)).toHaveCount(0);
  await expect(page.getByText("Unsaved changes: 1")).toBeVisible();
  await page.getByRole("radio", { name: "Password and a second step" }).check();
  await expect(step(page, "Authenticator app")).toBeChecked();
  await expect(page.getByRole("button", { name: "Save changes" })).toHaveCount(0);
  expect(sentTo(stubs, "PUT", SETTINGS_PATH)).toHaveLength(0);
});

test("second steps changed by someone else are said in words", async ({ page }) => {
  const overrides: Overrides = {};
  await open(page, overrides);
  await step(page, "Recovery codes").uncheck();
  overrides[`PUT ${STEPS_PATH}`] = { status: 412, json: ERROR("conflict") };
  overrides[`GET ${STEPS_PATH}`] = {
    json: { ...ORG_SETTINGS["sign_in.second_steps"], value: ["passkey"], version: 1 },
  };
  await save(page);
  await expect(page.getByText("Someone else changed this to Passkey while you were here.")).toBeVisible();
  await expect(step(page, "Authenticator app")).toBeChecked();
});

/** Goes to My tokens through the account menu (the same page instance, its queries cached) and opens New token. */
async function tokenLifetimes(page: Page) {
  await page.getByRole("button", { name: /^Signed in as / }).click();
  await page.getByRole("menuitem", { name: "My tokens" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("My tokens");
  await page.getByRole("button", { name: "New token" }).click();
  return page.getByLabel("Expires after").getByRole("option");
}
const UP_TO_30 = ["7 days", "The longest your organization allows"];

test("a lower token lifetime saved here is the one My tokens offers next, without waiting", async ({ page }) => {
  const overrides: Overrides = {};
  const stubs = await open(page, overrides);
  await field(page, TOKEN).fill("30");
  overrides["GET /api/v1/me"] = { json: { ...ME, max_token_lifetime_days: 30 } };
  await save(page);
  await expect(page.getByRole("status").getByText("Saved.")).toBeVisible();
  await expect.poll(() => stubs.sent.filter((s) => s.path === "/api/v1/me").length).toBeGreaterThan(1);
  await expect(await tokenLifetimes(page)).toHaveText(UP_TO_30);
});

test("another admin's token lifetime change reads /me again", async ({ page }) => {
  const overrides: Overrides = {};
  await runningClock(page);
  const stubs = await stubApi(page, overrides);
  await page.goto("/org/sign-in");
  await stubs.settled();
  await expect(field(page, TOKEN)).toHaveValue("90");
  overrides[`GET ${SETTINGS_PATH}token.max_days`] = {
    json: { ...ORG_SETTINGS["token.max_days"], value: 30, version: 4 },
  };
  overrides["GET /api/v1/me"] = { json: { ...ME, max_token_lifetime_days: 30 } };
  await nextPoll(page);
  await expect(field(page, TOKEN)).toHaveValue("30");
  await expect.poll(() => stubs.sent.filter((s) => s.path === "/api/v1/me").length).toBeGreaterThan(1);
  await expect(await tokenLifetimes(page)).toHaveText(UP_TO_30);
});

test("Add provider checks its fields, sends them once, and never asks for the secret itself", async ({ page }) => {
  const stubs = await open(page);
  await page.getByRole("button", { name: "Add provider" }).click();
  const form = page.getByRole("dialog", { name: "Add provider" });
  await expect(form.getByRole("textbox", { name: "Name" })).toBeFocused();
  await form.getByRole("textbox", { name: "Name" }).fill("Entra");
  await form.getByRole("textbox", { name: "Issuer" }).fill("http://login.example.com");
  await form.getByRole("textbox", { name: "Client id" }).fill("abc");
  await form.getByRole("button", { name: "Save" }).click();
  await expect(form.getByText("Enter an address that starts with https://.")).toBeVisible();
  await expect(form.getByText("Fill in this field.")).toBeVisible();
  expect(sentTo(stubs, "POST", PROVIDERS_PATH)).toHaveLength(0);
  await form.getByRole("textbox", { name: "Issuer" }).fill("https://login.example.com");
  await form.getByRole("textbox", { name: "Client secret reference" }).fill("org/entra");
  await form.getByText("More options").click();
  await expect(form.getByRole("checkbox", { name: "This provider owns its email domains" })).not.toBeChecked();
  await form.getByRole("checkbox", { name: "This provider owns its email domains" }).check();
  await form.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText("Entra is added. Test it before people use it.")).toBeVisible();
  const posts = sentTo(stubs, "POST", PROVIDERS_PATH);
  expect(posts.map((s) => s.request.postDataJSON())).toEqual([
    {
      name: "Entra",
      issuer: "https://login.example.com",
      client_id: "abc",
      client_secret_ref: "org/entra",
      owns_email_domains: true,
    },
  ]);
  expect(await posts[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
});

test("Edit keeps what was typed over a 412 and sends on the new version", async ({ page }) => {
  const overrides: Overrides = {};
  const stubs = await open(page, overrides);
  await act(page, "Okta", "Edit");
  const form = page.getByRole("dialog", { name: "Edit Okta" });
  for (const [name, value] of [
    ["Issuer", OKTA?.issuer ?? ""],
    ["Client id", OKTA?.client_id ?? ""],
  ] as const) {
    const fixed = form.getByRole("textbox", { name });
    await expect(fixed).toHaveValue(value);
    await expect(fixed).not.toBeEditable();
  }
  const owns = form.getByRole("checkbox", { name: "This provider owns its email domains" });
  await expect(owns).toBeChecked();
  await form.getByRole("textbox", { name: "Name" }).fill("Okta SSO");
  await owns.uncheck();
  overrides[`PATCH ${OKTA_PATH}`] = { status: 412, json: ERROR("conflict") };
  overrides[`GET ${PROVIDERS_PATH}`] = { json: { items: [{ ...OKTA, version: 5 }] } };
  await form.getByRole("button", { name: "Save" }).click();
  await expect(form.getByText("What you typed is kept")).toBeVisible();
  await expect(form.getByRole("textbox", { name: "Name" })).toHaveValue("Okta SSO");
  await expect(owns).not.toBeChecked();
  delete overrides[`PATCH ${OKTA_PATH}`];
  await form.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText("Okta SSO is saved.")).toBeVisible();
  const patches = sentTo(stubs, "PATCH", OKTA_PATH);
  expect(await Promise.all(patches.map((s) => s.request.headerValue("If-Match")))).toEqual(['"4"', '"5"']);
  expect(patches.map((s) => s.request.postDataJSON().owns_email_domains)).toEqual([false, false]);
});

test("Cancel drops what was typed: Edit starts from what is saved", async ({ page }) => {
  await open(page);
  await act(page, "Okta", "Edit");
  const form = page.getByRole("dialog", { name: "Edit Okta" });
  await form.getByRole("textbox", { name: "Name" }).fill("Okta SSO");
  await form.getByRole("button", { name: "Cancel" }).click();
  await expect(form).toHaveCount(0);
  await act(page, "Okta", "Edit");
  await expect(form.getByRole("textbox", { name: "Name" })).toHaveValue("Okta");
});

test("Turn off and Delete of a provider changed since it was read say so", async ({ page }) => {
  await open(page, {
    [`PATCH ${OKTA_PATH}`]: { status: 412, json: ERROR("conflict") },
    [`DELETE ${OKTA_PATH}`]: { status: 412, json: ERROR("conflict") },
  });
  const changed = "Someone else changed Okta since you opened this, so nothing was done.";
  await act(page, "Okta", "Turn off");
  await fitsEverywhere(page, page.getByRole("dialog"), { modal: true });
  await page.getByRole("dialog").getByRole("button", { name: "Turn off" }).click();
  await expect(page.getByRole("alert")).toContainText(changed);
  await act(page, "Okta", "Delete");
  await page.getByRole("dialog").getByRole("button", { name: "Delete" }).click();
  await expect(page.getByRole("alert")).toContainText(changed);
});

test("Test says each check's outcome", async ({ page }) => {
  await open(page);
  await act(page, "Okta", "Test");
  await expect(page.getByText("Okta: every check passed.")).toBeVisible();
  await act(page, "Google", "Test");
  await expect(page.getByText("Google: a check did not pass.")).toBeVisible();
  await expect(page.getByText("Provider's keys: the provider could not be reached.")).toBeVisible();
});

test("Turn off asks first, and a refusal that keeps an admin's way in is said", async ({ page }) => {
  const overrides: Overrides = {};
  const stubs = await open(page, overrides);
  await act(page, "Okta", "Turn off");
  await expect(page.getByRole("dialog")).toContainText("Turn off Okta?");
  expect(sentTo(stubs, "PATCH", OKTA_PATH)).toHaveLength(0);
  overrides[`PATCH ${OKTA_PATH}`] = { status: 409, json: ERROR("admins_would_lose_access") };
  await page.getByRole("dialog").getByRole("button", { name: "Turn off" }).click();
  await expect(page.getByRole("alert")).toContainText("an organization admin would have no way to sign in.");
  await expect(page.getByRole("dialog")).toHaveCount(0);
  delete overrides[`PATCH ${OKTA_PATH}`];
  await act(page, "Okta", "Turn off");
  await page.getByRole("dialog").getByRole("button", { name: "Turn off" }).click();
  await expect(page.getByText("Okta is off.")).toBeVisible();
  const patch = sentTo(stubs, "PATCH", OKTA_PATH)[1];
  expect(patch?.request.postDataJSON()).toEqual({ enabled: false });
  expect(await patch?.request.headerValue("If-Match")).toBe('"4"');
});

test("Turn on needs no question; Delete does, on its version", async ({ page }) => {
  const stubs = await open(page);
  await act(page, "Google", "Turn on");
  await expect(page.getByText("Google is on.")).toBeVisible();
  await act(page, "Okta", "Delete");
  await page.getByRole("dialog").getByRole("button", { name: "Delete" }).click();
  await expect(page.getByText("Okta is deleted.")).toBeVisible();
  const deletes = sentTo(stubs, "DELETE", OKTA_PATH);
  expect(deletes).toHaveLength(1);
  expect(await deletes[0]?.request.headerValue("If-Match")).toBe('"4"');
});

test("anyone who is not an organization admin reads no access", async ({ page }) => {
  await open(
    page,
    Object.fromEntries(
      Object.keys(ORG_SETTINGS).map((k) => [`GET ${SETTINGS_PATH}${k}`, { status: 403, json: ERROR("forbidden") }]),
    ),
  );
  await expect(page.getByText("No access")).toBeVisible();
  await expect(page.getByRole("button", { name: "Add provider" })).toHaveCount(0);
});
