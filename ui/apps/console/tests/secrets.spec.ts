// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Secrets (`/w/{ws}/settings/secrets`): the list and its search; New, Replace, Edit comment and Delete with what each
// sends; a value is in no page text, storage or second request, and leaves its field when it is sent or the form
// closes; no idempotency key goes with a value; a 403, 409, 412 and a lost answer said in the page's words.
import { expect, test, type Page } from "@playwright/test";
import { GIT_SERVED } from "../src/lib/notebooks/served";
import { SECRETS_SERVED } from "../src/lib/secrets/served";
import { ERROR } from "./auth-helpers";
import { nextPoll, runningClock, NOW, SECRETS, stubApi, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const PATH = "/w/acme/settings/secrets";
const [GIT, PG] = SECRETS.items;
const VALUE = "hunter2-value";

async function open(page: Page, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(PATH);
  await stubs.settled();
  return stubs;
}
const sentTo = (stubs: Awaited<ReturnType<typeof open>>, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);
const row = (page: Page, name: string) => page.getByRole("region", { name: "Secrets" }).getByRole("row", { name });

// The page's own tests run once its routes are served; until then its address is not found
// (`secrets-unserved.spec.ts`).
test.skip(!SECRETS_SERVED, "PG2-g: the secrets routes are not served yet");

const more = (page: Page, name: string) => page.getByRole("button", { name: `More actions: ${name}` });
async function choose(page: Page, name: string, item: string) {
  await more(page, name).click();
  await page.getByRole("menuitem", { name: item }).click();
}

/** Opens New secret and fills it for `main.sales`. */
async function fillNew(page: Page) {
  await page.getByRole("button", { name: "New secret" }).click();
  const form = page.getByRole("dialog", { name: "New secret" });
  await form.getByRole("combobox", { name: "Catalog" }).selectOption("main");
  await form.getByRole("combobox", { name: "Schema" }).selectOption("sales");
  await form.getByRole("textbox", { name: "Name" }).fill("api_key");
  await form.getByRole("textbox", { name: "Value" }).fill(VALUE);
  return form;
}

/** The form has left the page. A closed dialog stays in it for a moment, hidden, and a role finds only what is shown. */
async function closed(page: Page) {
  await expect(page.locator("dialog textarea")).toHaveCount(0);
}

/** The value is nowhere a person, another page or a later visit could read it. */
async function nowhere(page: Page) {
  const found = await page.evaluate((value) => {
    const fields = [...document.querySelectorAll<HTMLInputElement>("input, textarea")].map((f) => f.value);
    const kept = [localStorage, sessionStorage].map((s) => JSON.stringify(s));
    return [document.documentElement.outerHTML, location.href, JSON.stringify(history.state), ...fields, ...kept].some(
      (text) => text?.includes(value),
    );
  }, VALUE);
  expect(found).toBe(false);
}

test("the list shows what each secret is for, its owner and when its value was replaced", async ({ page }) => {
  await open(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Secrets");
  const git = row(page, "git_token").getByRole("cell");
  await expect(git.nth(0)).toContainText("main.sales.git_token");
  await expect(git.nth(0)).toContainText("Reads the sales repository.");
  await expect(git.nth(1)).toHaveText("Git, on github.com");
  await expect(git.nth(2)).toHaveText("usr_asha");
  await expect(git.nth(3)).toHaveText("Nov 20, 2026");
  await expect(row(page, "pg_password").getByRole("cell").nth(1)).toHaveText("Queries and jobs");
  await expect(row(page, "pg_password").getByRole("cell").nth(3)).toHaveText("Never");

  await page.getByRole("searchbox", { name: "Find a secret" }).fill("OPS");
  await expect(row(page, "pg_password")).toBeVisible();
  await expect(row(page, "git_token")).toHaveCount(0);
  await page.getByRole("searchbox", { name: "Find a secret" }).fill("zzz");
  await expect(page.getByText("No secret matches")).toBeVisible();
});

test("New secret sends the value once, without a key, and keeps it nowhere", async ({ page }) => {
  const made = { ...PG, id: "sec_new", name: "api_key", full_name: "main.sales.api_key", schema_id: "sch_sales" };
  const stubs = await open(page, { [`POST ${W}/secrets`]: { status: 201, json: made } });
  const form = await fillNew(page);
  const value = form.getByRole("textbox", { name: "Value" });
  await expect(value).toHaveCSS("-webkit-text-security", "disc");
  await form.getByRole("checkbox", { name: "Show the value" }).check();
  await expect(value).toHaveCSS("-webkit-text-security", "none");
  await form.getByRole("button", { name: "Create secret" }).click();

  await expect(page.getByRole("status").getByText("Created the secret api_key.")).toBeVisible();
  await expect(form).toHaveCount(0);
  await expect(page.getByRole("button", { name: "New secret" })).toBeFocused();
  const sent = sentTo(stubs, "POST", `${W}/secrets`);
  expect(sent).toHaveLength(1);
  expect(sent[0]?.request.postDataJSON()).toEqual({
    schema_id: "sch_sales",
    name: "api_key",
    kind: "generic",
    value: VALUE,
  });
  expect(sent[0]?.request.headers()["idempotency-key"]).toBeUndefined();
  expect(stubs.sent.filter((s) => `${s.request.url()}${s.request.postData() ?? ""}`.includes(VALUE))).toHaveLength(1);
  await closed(page);
  await nowhere(page);
});

test("the page and its forms fit every screen", async ({ page }) => {
  await open(page);
  await fitsEverywhere(page, page.getByRole("main"));
  const form = await fillNew(page);
  if (GIT_SERVED) await form.getByRole("combobox", { name: "Used for" }).selectOption("Git sign-in");
  await fitsEverywhere(page, form, { modal: true });
  await form.getByRole("button", { name: "Cancel" }).click();
  await choose(page, GIT.full_name, "Replace value");
  await fitsEverywhere(page, page.getByRole("dialog", { name: "Replace the value of git_token" }), { modal: true });
});

test("New secret names what is missing and sends nothing", async ({ page }) => {
  const stubs = await open(page);
  await page.getByRole("button", { name: "New secret" }).click();
  const form = page.getByRole("dialog", { name: "New secret" });
  await expect(form.getByRole("combobox", { name: "Catalog" })).toBeFocused();
  // An external database's catalog keeps no secrets.
  await expect(form.getByRole("combobox", { name: "Catalog" }).getByRole("option")).toHaveText([
    "Choose a catalog",
    "main",
  ]);
  if (GIT_SERVED) {
    await form.getByRole("combobox", { name: "Used for" }).selectOption("Git sign-in");
    await form.getByRole("textbox", { name: "Git host" }).fill("https://github.com");
  }
  await form.getByRole("button", { name: "Create secret" }).click();
  for (const text of ["Choose the catalog.", "Enter a name for the secret.", "Enter the value."])
    await expect(form.getByText(text)).toBeVisible();
  if (GIT_SERVED) await expect(form.getByText("Give the host only")).toBeVisible();
  await expect(form.getByRole("combobox", { name: "Catalog" })).toBeFocused();
  expect(sentTo(stubs, "POST", `${W}/secrets`)).toHaveLength(0);
});

/** From now on notes what the value's field holds at the moment the dialog closes, and reads it. */
async function atClose(page: Page) {
  await page.evaluate(() => {
    const dialog = document.querySelector<HTMLDialogElement>("dialog[open]");
    const field = dialog?.querySelector("textarea");
    if (!dialog || !field) throw new Error("no open form with a value");
    const close = dialog.close.bind(dialog);
    dialog.close = () => {
      document.body.dataset.atClose = `held:${field.value}`;
      close();
    };
  });
  return () => page.evaluate(() => document.body.dataset.atClose);
}

test("a refused value stays to be sent again, and is gone when the form closes", async ({ page }) => {
  await open(page, { [`POST ${W}/secrets`]: { status: 403, json: ERROR("permission_denied") } });
  const form = await fillNew(page);
  await form.getByRole("button", { name: "Create secret" }).click();
  await expect(form.getByRole("alert")).toContainText("You may not create secrets in this schema.");
  await expect(form.getByRole("textbox", { name: "Value" })).toHaveValue(VALUE);
  await expect(page.locator("dialog textarea")).toHaveCount(1);
  const held = await atClose(page);
  await form.getByRole("button", { name: "Cancel" }).click();
  await closed(page);
  // Its field was empty before the dialog closed.
  expect(await held()).toBe("held:");
  await nowhere(page);
  await page.getByRole("button", { name: "New secret" }).click();
  await expect(form.getByRole("textbox", { name: "Value" })).toHaveValue("");
});

for (const [status, text] of [
  [409, "already has something named api_key"],
  [502, "may or may not be saved"],
] as const)
  test(`a ${status} to a new secret is said and the list read again`, async ({ page }) => {
    const stubs = await open(page, { [`POST ${W}/secrets`]: { status, json: ERROR("x") } });
    const before = sentTo(stubs, "GET", `${W}/secrets`).length;
    const form = await fillNew(page);
    await form.getByRole("button", { name: "Create secret" }).click();
    await expect(form.getByRole("alert")).toContainText(text);
    await expect.poll(() => sentTo(stubs, "GET", `${W}/secrets`).length).toBeGreaterThan(before);
    expect(sentTo(stubs, "POST", `${W}/secrets`)).toHaveLength(1);
  });

test("Replace value sends the new value with the secret's kind and host", async ({ page }) => {
  const path = `${W}/secrets/${GIT.id}:rotate`;
  const stubs = await open(page, { [`POST ${path}`]: { json: GIT } });
  await choose(page, GIT.full_name, "Replace value");
  const form = page.getByRole("dialog", { name: "Replace the value of git_token" });
  await expect(form.getByRole("textbox", { name: "New value" })).toBeFocused();
  await expect(form.getByRole("textbox", { name: "New value" })).toHaveValue("");
  await expect(form.getByRole("textbox", { name: "Git host" })).toHaveValue("github.com");
  await form.getByRole("textbox", { name: "New value" }).fill(VALUE);
  await form.getByRole("button", { name: "Replace value" }).click();
  await expect(page.getByRole("status").getByText("Replaced the value of git_token.")).toBeVisible();
  await expect(more(page, GIT.full_name)).toBeFocused();
  const sent = sentTo(stubs, "POST", path);
  expect(sent).toHaveLength(1);
  expect(sent[0]?.request.postDataJSON()).toEqual({ value: VALUE, kind: "git_credential", host: "github.com" });
  expect(sent[0]?.request.headers()["idempotency-key"]).toBeUndefined();
  await closed(page);
  await nowhere(page);
});

test("a comment is saved on the version read, and a newer one is loaded first", async ({ page }) => {
  const path = `${W}/secrets/${GIT.id}`;
  const overrides: Overrides = { [`PATCH ${path}`]: { status: 412, json: ERROR("precondition_failed") } };
  const stubs = await open(page, overrides);
  await choose(page, GIT.full_name, "Edit comment");
  const form = page.getByRole("dialog", { name: "Comment of git_token" });
  await form.getByRole("textbox", { name: "Comment" }).fill("Mine");
  await form.getByRole("button", { name: "Save comment" }).click();
  await expect(form.getByRole("alert")).toContainText("Someone else changed git_token");

  // A read that fails is not the current version: the draft stays, and the form says so.
  overrides[`GET ${W}/secrets`] = { status: 403, json: ERROR("permission_denied") };
  await form.getByRole("button", { name: "Load current version" }).click();
  await expect(form.getByRole("alert")).toContainText("The current version of git_token could not be read");
  await expect(form.getByRole("textbox", { name: "Comment" })).toHaveValue("Mine");

  const theirs = { ...GIT, comment: "Theirs", version: 5 };
  overrides[`GET ${W}/secrets`] = { json: { items: [theirs, PG] } };
  overrides[`PATCH ${path}`] = { json: { ...theirs, comment: null, version: 6 } };
  await form.getByRole("button", { name: "Load current version" }).click();
  await expect(form.getByRole("textbox", { name: "Comment" })).toHaveValue("Theirs");
  await form.getByRole("textbox", { name: "Comment" }).fill(" ");
  await form.getByRole("button", { name: "Save comment" }).click();
  await expect(page.getByRole("status").getByText("Saved the comment of git_token.")).toBeVisible();
  const sent = sentTo(stubs, "PATCH", path);
  expect(sent.map((s) => s.request.headers()["if-match"])).toEqual(['"4"', '"5"']);
  expect(sent[1]?.request.postDataJSON()).toEqual({ comment: null });
});

test("a save that ends after its form was closed leaves the form opened since alone", async ({ page }) => {
  await open(page);
  let answer = () => {};
  const answered = new Promise<void>((resolve) => (answer = resolve));
  await page.route(`**${W}/secrets/${GIT.id}`, async (route) => {
    if (route.request().method() !== "PATCH") return route.fallback();
    await answered;
    await route.fulfill({ json: { ...GIT, comment: "Mine", version: 5 } });
  });
  await choose(page, GIT.full_name, "Edit comment");
  const first = page.getByRole("dialog", { name: "Comment of git_token" });
  await first.getByRole("textbox", { name: "Comment" }).fill("Mine");
  await first.getByRole("button", { name: "Save comment" }).click();
  await first.getByRole("button", { name: "Cancel" }).click();

  await choose(page, PG.full_name, "Edit comment");
  const second = page.getByRole("dialog", { name: `Comment of ${PG.name}` });
  await second.getByRole("textbox", { name: "Comment" }).fill("Draft");
  answer();
  await expect(page.getByText("Saved the comment of git_token.")).toBeVisible();
  await expect(second.getByRole("textbox", { name: "Comment" })).toHaveValue("Draft");
});

test("Delete asks for the name, says the value is gone for good, and sends the version", async ({ page }) => {
  const path = `${W}/objects/${PG.id}`;
  const overrides: Overrides = { [`DELETE ${path}`]: { status: 403, json: ERROR("permission_denied") } };
  const stubs = await open(page, overrides);
  const remove = async () => {
    await choose(page, PG.full_name, "Delete");
    const dialog = page.getByRole("dialog", { name: "Delete pg_password?" });
    await fitsEverywhere(page, dialog, { modal: true });
    await expect(dialog).toContainText("does not go to Recently deleted");
    await expect(dialog.getByRole("button", { name: "Delete" })).toBeDisabled();
    await dialog.getByLabel("Type pg_password to confirm").fill("pg_password");
    await dialog.getByRole("button", { name: "Delete" }).click();
    await expect(dialog).toBeHidden();
  };
  await remove();
  await expect(page.getByRole("alert")).toContainText("Only the owner of pg_password");
  await expect(row(page, "pg_password")).toBeVisible();

  // Deleted by someone else, or hidden from this person by now: the answer is the same, so no word of success.
  overrides[`DELETE ${path}`] = { status: 404, json: ERROR("not_found") };
  overrides[`GET ${W}/secrets`] = { json: { items: [GIT] } };
  await remove();
  await expect(page.getByRole("alert")).toContainText("no longer exists, or you can no longer see it");
  await expect(page.getByText("Deleted pg_password.")).toHaveCount(0);
  await expect(row(page, "pg_password")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "New secret" })).toBeFocused();

  overrides[`GET ${W}/secrets`] = { json: { items: [PG, GIT] } };
  overrides[`DELETE ${path}`] = {
    json: { id: PG.id, kind: "secret", full_name: PG.full_name, in_trash: false },
  };
  await page.reload();
  await expect(row(page, "pg_password")).toBeVisible();
  overrides[`GET ${W}/secrets`] = { json: { items: [GIT] } };
  await remove();
  await expect(page.getByRole("status").getByText("Deleted pg_password.")).toBeVisible();
  await expect(page.getByRole("alert")).toHaveCount(0);
  await expect(row(page, "pg_password")).toHaveCount(0);
  expect(sentTo(stubs, "DELETE", path)[0]?.request.headers()["if-match"]).toBe('"1"');
});

test("another tab's change is read again, without closing the form", async ({ page }) => {
  const overrides: Overrides = {};
  await runningClock(page);
  const stubs = await stubApi(page, overrides);
  await page.goto(PATH);
  await stubs.settled();
  await choose(page, GIT.full_name, "Replace value");
  await page.getByRole("textbox", { name: "New value" }).fill(VALUE);
  overrides[`GET ${W}/secrets`] = { json: { items: [GIT] } };
  await nextPoll(page);
  // The list is behind the open dialog, so no role finds it.
  await expect(page.getByText(PG.full_name)).toHaveCount(0);
  await expect(page.getByRole("textbox", { name: "New value" })).toHaveValue(VALUE);
});

test("no secrets and no list are said", async ({ page }) => {
  const overrides: Overrides = { [`GET ${W}/secrets`]: { json: { items: [] } } };
  await open(page, overrides);
  await expect(page.getByText("No secrets yet")).toBeVisible();
  overrides[`GET ${W}/secrets`] = { status: 403, json: ERROR("permission_denied") };
  await page.reload();
  await expect(page.getByRole("main").getByRole("alert")).toBeVisible();
  await expect(page.getByText("No secrets yet")).toHaveCount(0);
});
