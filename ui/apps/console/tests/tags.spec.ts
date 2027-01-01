// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Governed tags (`/w/{ws}/settings/tags`): the list and its search; New, Edit and Delete with what each sends; an
// edit sends only what was changed; a 403, 404, 409 and a lost answer said in the page's words.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { nextPoll, NOW, runningClock, stubApi, TAGS, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const [LEVEL, TEAM] = TAGS.items;

async function open(page: Page, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto("/w/acme/settings/tags");
  await stubs.settled();
  return stubs;
}
const sentTo = (stubs: Awaited<ReturnType<typeof open>>, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);
const row = (page: Page, key: string) => page.getByRole("region", { name: "Tags" }).getByRole("row", { name: key });
const more = (page: Page, key: string) => page.getByRole("button", { name: `More actions: ${key}` });
async function choose(page: Page, key: string, item: string) {
  await more(page, key).click();
  await page.getByRole("menuitem", { name: item }).click();
}

test("the settings do not list the page, which shows each tag's values, owner and last change", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page);
  await page.goto("/w/acme/settings");
  await stubs.settled();
  await expect(page.getByRole("main").getByRole("link", { name: "General settings" })).toBeVisible();
  await expect(page.getByRole("main").getByRole("link", { name: "Tags" })).toHaveCount(0);
  await page.goto("/w/acme/settings/tags");
  await stubs.settled();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Tags");
  const level = row(page, "sensitivity").getByRole("cell");
  await expect(level.nth(0)).toContainText("How careful to be with the data.");
  await expect(level.nth(1).getByRole("listitem")).toHaveText(["public", "internal", "personal data"]);
  await expect(level.nth(2)).toHaveText("Asha Rao");
  await expect(level.nth(3)).toHaveText("Nov 20, 2026");
  await expect(row(page, "reviewed").getByRole("cell").nth(1)).toHaveText("Takes no value");

  await page.getByRole("searchbox", { name: "Find a tag" }).fill("PERSONAL");
  await expect(row(page, "sensitivity")).toBeVisible();
  await expect(row(page, "reviewed")).toHaveCount(0);
  await page.getByRole("searchbox", { name: "Find a tag" }).fill("zzz");
  await expect(page.getByText("No tag matches")).toBeVisible();
});

test("New tag sends the key, its values and an idempotency key", async ({ page }) => {
  const made = { ...TEAM, id: "tag_new", key: "region" };
  const stubs = await open(page, { [`POST ${W}/tags`]: { status: 201, json: made } });
  await page.getByRole("button", { name: "New tag" }).click();
  const form = page.getByRole("dialog", { name: "New tag", exact: true });
  await expect(form.getByRole("textbox", { name: "Key" })).toBeFocused();
  await form.getByRole("textbox", { name: "Key" }).fill(" region ");
  await form.getByRole("textbox", { name: "Allowed values" }).fill("eu\n\n us \n");
  await form.getByRole("button", { name: "Create tag" }).click();
  await expect(page.getByRole("status").getByText("Created the tag region.")).toBeVisible();
  await expect(form).toHaveCount(0);
  await expect(page.getByRole("button", { name: "New tag" })).toBeFocused();
  const sent = sentTo(stubs, "POST", `${W}/tags`);
  expect(sent).toHaveLength(1);
  expect(sent[0]?.request.postDataJSON()).toEqual({ key: "region", allowed_values: ["eu", "us"] });
  expect(sent[0]?.request.headers()["idempotency-key"]).toBeTruthy();
});

test("New tag names what is wrong and sends nothing", async ({ page }) => {
  const stubs = await open(page);
  await page.getByRole("button", { name: "New tag" }).click();
  const form = page.getByRole("dialog", { name: "New tag", exact: true });
  await form.getByRole("textbox", { name: "Allowed values" }).fill("eu\neu");
  await form.getByRole("button", { name: "Create tag" }).click();
  await expect(form.getByText("Give the tag a key.")).toBeVisible();
  await expect(form.getByText("eu is in the list twice.")).toBeVisible();
  await expect(form.getByRole("textbox", { name: "Key" })).toBeFocused();
  expect(sentTo(stubs, "POST", `${W}/tags`)).toHaveLength(0);
});

for (const [status, code, text] of [
  [403, "permission_denied", "You may not create tags in this workspace."],
  [409, "KRISHIV_TAG_EXISTS", "This workspace already has a tag region."],
  [502, "x", "may or may not be saved"],
] as const)
  test(`a ${status} to a new tag is said, the form is kept and the list read again`, async ({ page }) => {
    const stubs = await open(page, { [`POST ${W}/tags`]: { status, json: ERROR(code) } });
    const before = sentTo(stubs, "GET", `${W}/tags`).length;
    await page.getByRole("button", { name: "New tag" }).click();
    const form = page.getByRole("dialog", { name: "New tag", exact: true });
    await form.getByRole("textbox", { name: "Key" }).fill("region");
    await form.getByRole("button", { name: "Create tag" }).click();
    await expect(form.getByRole("alert")).toContainText(text);
    await expect(form.getByRole("textbox", { name: "Key" })).toHaveValue("region");
    await expect.poll(() => sentTo(stubs, "GET", `${W}/tags`).length).toBeGreaterThan(before);
  });

test("Edit sends only what was changed, and says when a value is still in use", async ({ page }) => {
  const path = `${W}/tags/${LEVEL.id}`;
  const overrides: Overrides = { [`PATCH ${path}`]: { status: 409, json: ERROR("KRISHIV_TAG_VALUE_IN_USE") } };
  const stubs = await open(page, overrides);
  const button = more(page, "sensitivity");
  await choose(page, "sensitivity", "Edit");
  const form = page.getByRole("dialog", { name: "Edit the tag sensitivity", exact: true });
  await expect(form.getByRole("textbox", { name: "Allowed values" })).toBeFocused();
  await expect(form.getByRole("textbox", { name: "Key" })).toHaveCount(0);
  await fitsEverywhere(page, form, { modal: true });
  await form.getByRole("textbox", { name: "Allowed values" }).fill("public\ninternal");
  await form.getByRole("button", { name: "Save tag" }).click();
  await expect(form.getByRole("alert")).toContainText("still on some data in a way the new values do not allow");

  overrides[`PATCH ${path}`] = { json: { ...LEVEL, description: undefined } };
  await form.getByRole("textbox", { name: "Allowed values" }).fill(LEVEL.allowed_values.join("\n"));
  await form.getByRole("textbox", { name: "Description" }).fill("");
  await form.getByRole("button", { name: "Save tag" }).click();
  await expect(page.getByRole("status").getByText("Saved the tag sensitivity.")).toBeVisible();
  await expect(button).toBeFocused();
  expect(sentTo(stubs, "PATCH", path).map((s) => s.request.postDataJSON())).toEqual([
    { allowed_values: ["public", "internal"] },
    { description: "" },
  ]);
});

test("Save keeps a value someone else added while the form was open", async ({ page }) => {
  const path = `${W}/tags/${LEVEL.id}`;
  const overrides: Overrides = { [`PATCH ${path}`]: { json: LEVEL } };
  const stubs = await open(page, overrides);
  await choose(page, "sensitivity", "Edit");
  const form = page.getByRole("dialog", { name: "Edit the tag sensitivity", exact: true });
  await form.getByRole("textbox", { name: "Allowed values" }).fill([...LEVEL.allowed_values, "restricted"].join("\n"));
  overrides[`GET ${path}`] = { json: { ...LEVEL, allowed_values: [...LEVEL.allowed_values, "secret"] } };
  await form.getByRole("button", { name: "Save tag" }).click();
  await expect(page.getByRole("status").getByText("Saved the tag sensitivity.")).toBeVisible();
  expect(sentTo(stubs, "PATCH", path).map((s) => s.request.postDataJSON())).toEqual([
    { allowed_values: [...LEVEL.allowed_values, "secret", "restricted"] },
  ]);
});

test("a tag changed between the read and the save is said, and Save again takes both changes", async ({ page }) => {
  const path = `${W}/tags/${LEVEL.id}`;
  const overrides: Overrides = { [`PATCH ${path}`]: { status: 412, json: ERROR("precondition_failed") } };
  const stubs = await open(page, overrides);
  await choose(page, "sensitivity", "Edit");
  const form = page.getByRole("dialog", { name: "Edit the tag sensitivity", exact: true });
  const typed = [...LEVEL.allowed_values, "restricted"];
  await form.getByRole("textbox", { name: "Allowed values" }).fill(typed.join("\n"));
  await form.getByRole("button", { name: "Save tag" }).click();
  await expect(form.getByRole("alert")).toContainText("someone else changed the tag sensitivity");
  await expect(form.getByRole("textbox", { name: "Allowed values" })).toHaveValue(typed.join("\n"));
  await fitsEverywhere(page, form, { modal: true });

  const theirs = { ...LEVEL, allowed_values: [...LEVEL.allowed_values, "secret"], version: 4 };
  overrides[`GET ${path}`] = { json: theirs };
  overrides[`PATCH ${path}`] = { json: { ...theirs, version: 5 } };
  await form.getByRole("button", { name: "Save tag" }).click();
  await expect(page.getByRole("status").getByText("Saved the tag sensitivity.")).toBeVisible();
  const sent = sentTo(stubs, "PATCH", path);
  expect(sent.map((s) => s.request.headers()["if-match"])).toEqual(['"3"', '"4"']);
  expect(sent[1]?.request.postDataJSON()).toEqual({
    allowed_values: [...LEVEL.allowed_values, "secret", "restricted"],
  });
});

test("Save does not replace a description written meanwhile until the person has seen it", async ({ page }) => {
  const path = `${W}/tags/${LEVEL.id}`;
  const overrides: Overrides = { [`PATCH ${path}`]: { json: { ...LEVEL, version: 5 } } };
  const stubs = await open(page, overrides);
  await choose(page, "sensitivity", "Edit");
  const form = page.getByRole("dialog", { name: "Edit the tag sensitivity", exact: true });
  await form.getByRole("textbox", { name: "Description" }).fill("Mine.");
  const theirs = { ...LEVEL, description: "Theirs.", version: 4 };
  overrides[`GET ${path}`] = { json: theirs };
  // The list cannot be read again at first, so it does not show their description: Save again is refused too.
  overrides[`GET ${W}/tags`] = { status: 403, json: ERROR("permission_denied") };
  const reads = () => [path, `${W}/tags`].map((p) => sentTo(stubs, "GET", p).length);
  const [, lists = 0] = reads();
  for (const tries of [1, 2]) {
    await form.getByRole("button", { name: "Save tag" }).click();
    // The list's read too: until then the alert can be the last try's, and this try would read the list set below.
    await expect.poll(reads).toEqual([tries, lists + tries]);
    await expect(form.getByRole("alert")).toContainText("someone else changed the tag sensitivity");
  }
  overrides[`GET ${W}/tags`] = { json: { items: [theirs, TEAM] } };
  await form.getByRole("button", { name: "Save tag" }).click();
  await expect(row(page, "sensitivity")).toContainText("Theirs.");
  await expect(form.getByRole("alert")).toContainText("someone else changed the tag sensitivity");
  expect(sentTo(stubs, "PATCH", path)).toHaveLength(0);

  await form.getByRole("button", { name: "Save tag" }).click();
  await expect(page.getByRole("status").getByText("Saved the tag sensitivity.")).toBeVisible();
  const [sent] = sentTo(stubs, "PATCH", path);
  expect(sent?.request.headers()["if-match"]).toBe('"4"');
  expect(sent?.request.postDataJSON()).toEqual({ description: "Mine." });
});

test("Delete asks for the key and says what goes with the tag", async ({ page }) => {
  const path = `${W}/tags/${TEAM.id}`;
  const overrides: Overrides = { [`DELETE ${path}`]: { status: 403, json: ERROR("permission_denied") } };
  const stubs = await open(page, overrides);
  const remove = async (fits = false) => {
    await choose(page, "reviewed", "Delete");
    const dialog = page.getByRole("dialog", { name: "Delete the tag reviewed?" });
    await expect(dialog).toContainText("comes off all data that has it");
    if (fits) await fitsEverywhere(page, dialog, { modal: true });
    await expect(dialog.getByRole("button", { name: "Delete" })).toBeDisabled();
    await dialog.getByLabel("Type reviewed to confirm").fill("reviewed");
    await dialog.getByRole("button", { name: "Delete" }).click();
    await expect(dialog).toBeHidden();
  };
  await remove(true);
  await expect(page.getByRole("alert")).toContainText("Only the owner of reviewed");
  await expect(row(page, "reviewed")).toBeVisible();

  // Already deleted by someone else: what was asked for is done.
  overrides[`DELETE ${path}`] = { status: 404, json: ERROR("not_found") };
  overrides[`GET ${W}/tags`] = { json: { items: [LEVEL] } };
  await remove();
  await expect(page.getByRole("status").getByText("Deleted the tag reviewed.")).toBeVisible();
  await expect(page.getByRole("alert")).toHaveCount(0);
  await expect(row(page, "reviewed")).toHaveCount(0);
  expect(sentTo(stubs, "DELETE", path)).toHaveLength(2);
});

test("another person's change is read again, without closing the form", async ({ page }) => {
  const overrides: Overrides = {};
  await runningClock(page);
  const stubs = await stubApi(page, overrides);
  await page.goto("/w/acme/settings/tags");
  await stubs.settled();
  await page.getByRole("button", { name: "New tag" }).click();
  await page.getByRole("textbox", { name: "Key" }).fill("region");
  overrides[`GET ${W}/tags`] = { json: { items: [LEVEL] } };
  await nextPoll(page);
  await expect(row(page, "reviewed")).toHaveCount(0);
  await expect(page.getByRole("textbox", { name: "Key" })).toHaveValue("region");
});

test("a reserved tag is not in the list, and its key is refused", async ({ page }) => {
  const own = { ...LEVEL, id: "tag_cert", key: "krishiv.certification" };
  const overrides: Overrides = { [`GET ${W}/tags`]: { json: { items: [own, TEAM] } } };
  const stubs = await open(page, overrides);
  await expect(row(page, TEAM.key)).toBeVisible();
  await expect(row(page, own.key)).toHaveCount(0);
  await page.getByRole("button", { name: "New tag" }).click();
  const form = page.getByRole("dialog", { name: "New tag", exact: true });
  await form.getByRole("textbox", { name: "Key" }).fill("Krishiv.team");
  await form.getByRole("button", { name: "Create tag" }).click();
  await expect(form.getByText("Keys that start with krishiv. are reserved.")).toBeVisible();
  expect(sentTo(stubs, "POST", `${W}/tags`)).toHaveLength(0);

  overrides[`GET ${W}/tags`] = { json: { items: [own] } };
  await page.reload();
  await expect(page.getByText("No tags yet")).toBeVisible();
});

test("Cancel and Escape give the focus back to where the form was opened", async ({ page }) => {
  await open(page);
  await fitsEverywhere(page, page.getByRole("main"));
  await choose(page, "sensitivity", "Edit");
  const form = page.getByRole("dialog", { name: "Edit the tag sensitivity" });
  await form.getByRole("button", { name: "Cancel" }).click();
  await expect(form).toHaveCount(0);
  await expect(more(page, "sensitivity")).toBeFocused();
  await page.getByRole("button", { name: "New tag" }).click();
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "New tag" })).toBeFocused();
});

test("no tags and no list are said", async ({ page }) => {
  const overrides: Overrides = { [`GET ${W}/tags`]: { json: { items: [] } } };
  await open(page, overrides);
  await expect(page.getByText("No tags yet")).toBeVisible();
  overrides[`GET ${W}/tags`] = { status: 403, json: ERROR("permission_denied") };
  await page.reload();
  await expect(page.getByRole("main").getByRole("alert")).toBeVisible();
  await expect(page.getByText("No tags yet")).toHaveCount(0);
});
