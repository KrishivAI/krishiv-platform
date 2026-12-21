// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Secrets (`/w/{ws}/settings/secrets`): the list and its search; New, Replace, Edit comment and Delete with what each
// sends; a value is in no page text, storage or second request, and leaves its field when it is sent or the form
// closes; no idempotency key goes with a value; a 403, 409, 412 and a lost answer said in the page's words.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { nextPoll, runningClock, NOW, SECRETS, stubApi, type Overrides } from "./stubs";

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

/** Opens New secret and fills it for `main.sales`. */
async function fillNew(page: Page) {
  await page.getByRole("button", { name: "New secret" }).click();
  const form = page.getByRole("form", { name: "New secret" });
  await form.getByLabel("Catalog").selectOption("main");
  await form.getByLabel("Schema").selectOption("sales");
  await form.getByLabel("Name").fill("api_key");
  await form.getByRole("textbox", { name: "Value" }).fill(VALUE);
  return form;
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

test("the workspace's settings offer no way to the page while its routes are not served", async ({ page }) => {
  // `SECRETS_SERVED` (src/lib/secrets/served.ts) is false until the handlers are mounted; then the link comes back.
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page);
  await page.goto("/w/acme/settings");
  await stubs.settled();
  await expect(page.getByRole("heading", { name: "Settings", level: 1 })).toBeVisible();
  await expect(page.getByRole("main").getByRole("link", { name: "Secrets" })).toHaveCount(0);
});

test("New secret sends the value once, without a key, and keeps it nowhere", async ({ page }) => {
  const made = { ...PG, id: "sec_new", name: "api_key", full_name: "main.sales.api_key", schema_id: "sch_sales" };
  const stubs = await open(page, { [`POST ${W}/secrets`]: { status: 201, json: made } });
  const form = await fillNew(page);
  const value = form.getByRole("textbox", { name: "Value" });
  await expect(value).toHaveCSS("-webkit-text-security", "disc");
  await form.getByLabel("Show the value").check();
  await expect(value).toHaveCSS("-webkit-text-security", "none");
  await form.getByRole("button", { name: "Make secret" }).click();

  await expect(page.getByRole("status").getByText("Made the secret api_key.")).toBeVisible();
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
  await nowhere(page);
});

test("New secret names what is missing and sends nothing", async ({ page }) => {
  const stubs = await open(page);
  await page.getByRole("button", { name: "New secret" }).click();
  const form = page.getByRole("form", { name: "New secret" });
  await expect(form.getByLabel("Catalog")).toBeFocused();
  // An external database's catalog keeps no secrets.
  await expect(form.getByLabel("Catalog").getByRole("option")).toHaveText(["Choose a catalog", "main"]);
  await form.getByLabel("Used for").selectOption("Git sign-in");
  await form.getByLabel("Git host").fill("https://github.com");
  await form.getByRole("button", { name: "Make secret" }).click();
  for (const text of ["Choose the catalog.", "Give the secret a name.", "Enter the value."])
    await expect(form.getByText(text)).toBeVisible();
  await expect(form.getByText("Give the host only")).toBeVisible();
  await expect(form.getByLabel("Catalog")).toBeFocused();
  expect(sentTo(stubs, "POST", `${W}/secrets`)).toHaveLength(0);
});

test("a refused value stays to be sent again, and is gone when the form closes", async ({ page }) => {
  await open(page, { [`POST ${W}/secrets`]: { status: 403, json: ERROR("permission_denied") } });
  const form = await fillNew(page);
  await form.getByRole("button", { name: "Make secret" }).click();
  await expect(form.getByRole("alert")).toContainText("You may not make secrets in this schema.");
  await expect(form.getByRole("textbox", { name: "Value" })).toHaveValue(VALUE);
  await form.getByRole("button", { name: "Cancel" }).click();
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
    await form.getByRole("button", { name: "Make secret" }).click();
    await expect(form.getByRole("alert")).toContainText(text);
    await expect.poll(() => sentTo(stubs, "GET", `${W}/secrets`).length).toBeGreaterThan(before);
    expect(sentTo(stubs, "POST", `${W}/secrets`)).toHaveLength(1);
  });

test("Replace value sends the new value with the secret's kind and host", async ({ page }) => {
  const path = `${W}/secrets/${GIT.id}:rotate`;
  const stubs = await open(page, { [`POST ${path}`]: { json: GIT } });
  const button = page.getByRole("button", { name: "Replace value: main.sales.git_token" });
  await button.click();
  const form = page.getByRole("form", { name: "Replace the value of git_token" });
  await expect(form.getByRole("textbox", { name: "New value" })).toBeFocused();
  await expect(form.getByRole("textbox", { name: "New value" })).toHaveValue("");
  await expect(form.getByLabel("Git host")).toHaveValue("github.com");
  await form.getByRole("textbox", { name: "New value" }).fill(VALUE);
  await form.getByRole("button", { name: "Replace value" }).click();
  await expect(page.getByRole("status").getByText("Replaced the value of git_token.")).toBeVisible();
  await expect(button).toBeFocused();
  const sent = sentTo(stubs, "POST", path);
  expect(sent).toHaveLength(1);
  expect(sent[0]?.request.postDataJSON()).toEqual({ value: VALUE, kind: "git_credential", host: "github.com" });
  expect(sent[0]?.request.headers()["idempotency-key"]).toBeUndefined();
  await nowhere(page);
});

test("a comment is saved on the version read, and a newer one is loaded first", async ({ page }) => {
  const path = `${W}/secrets/${GIT.id}`;
  const overrides: Overrides = { [`PATCH ${path}`]: { status: 412, json: ERROR("precondition_failed") } };
  const stubs = await open(page, overrides);
  await page.getByRole("button", { name: "Edit comment: main.sales.git_token" }).click();
  const form = page.getByRole("form", { name: "Comment of git_token" });
  await form.getByLabel("Comment").fill("Mine");
  await form.getByRole("button", { name: "Save comment" }).click();
  await expect(form.getByRole("alert")).toContainText("Someone else changed git_token");

  // A read that fails is not the current version: the draft stays, and the form says so.
  overrides[`GET ${W}/secrets`] = { status: 403, json: ERROR("permission_denied") };
  await form.getByRole("button", { name: "Load current version" }).click();
  await expect(form.getByRole("alert")).toContainText("The current version of git_token could not be read");
  await expect(form.getByLabel("Comment")).toHaveValue("Mine");

  const theirs = { ...GIT, comment: "Theirs", version: 5 };
  overrides[`GET ${W}/secrets`] = { json: { items: [theirs, PG] } };
  overrides[`PATCH ${path}`] = { json: { ...theirs, comment: null, version: 6 } };
  await form.getByRole("button", { name: "Load current version" }).click();
  await expect(form.getByLabel("Comment")).toHaveValue("Theirs");
  await form.getByLabel("Comment").fill(" ");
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
  await page.getByRole("button", { name: "Edit comment: main.sales.git_token" }).click();
  const first = page.getByRole("form", { name: "Comment of git_token" });
  await first.getByLabel("Comment").fill("Mine");
  await first.getByRole("button", { name: "Save comment" }).click();
  await first.getByRole("button", { name: "Cancel" }).click();

  await page.getByRole("button", { name: `Edit comment: ${PG.full_name}` }).click();
  const second = page.getByRole("form", { name: `Comment of ${PG.name}` });
  await second.getByLabel("Comment").fill("Draft");
  answer();
  await expect(page.getByRole("status").getByText("Saved the comment of git_token.")).toBeVisible();
  await expect(second.getByLabel("Comment")).toHaveValue("Draft");
});

test("Delete asks for the name, says the value is gone for good, and sends the version", async ({ page }) => {
  const path = `${W}/objects/${PG.id}`;
  const overrides: Overrides = { [`DELETE ${path}`]: { status: 403, json: ERROR("permission_denied") } };
  const stubs = await open(page, overrides);
  const remove = async () => {
    await page.getByRole("button", { name: "Delete: main.ops.pg_password" }).click();
    const dialog = page.getByRole("dialog", { name: "Delete pg_password?" });
    await expect(dialog).toContainText("does not go to Recently deleted");
    await expect(dialog.getByRole("button", { name: "Delete" })).toBeDisabled();
    await dialog.getByLabel("Type pg_password to confirm").fill("pg_password");
    await dialog.getByRole("button", { name: "Delete" }).click();
    await expect(dialog).toBeHidden();
  };
  await remove();
  await expect(page.getByRole("alert")).toContainText("Only the owner of pg_password");
  await expect(row(page, "pg_password")).toBeVisible();

  // Already deleted by someone else: what was asked for is done.
  overrides[`DELETE ${path}`] = { status: 404, json: ERROR("not_found") };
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
  await page.getByRole("button", { name: "Replace value: main.sales.git_token" }).click();
  await page.getByRole("textbox", { name: "New value" }).fill(VALUE);
  overrides[`GET ${W}/secrets`] = { json: { items: [GIT] } };
  await nextPoll(page);
  await expect(row(page, "pg_password")).toHaveCount(0);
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
