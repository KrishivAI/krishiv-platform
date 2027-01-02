// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// One governed tag (`/w/{ws}/settings/tags/{tag}`): the data it is on; putting it on more, changing a value and taking
// it off with what each sends; a name that means nothing, or several things; refusals; and every width.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { nextPoll, NOTHING_AFFECTED, NOW, runningClock, stubApi, TAGGED, TAGS, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const LIST = `${W}/tags/tag_level/assignments`;
const ON_ORDER = `${W}/objects/table/tbl_order/tags/tag_level`;
const [ORDER, EMAIL] = TAGGED.items;
const lookup = (...kinds: string[]): Overrides => ({
  [`GET ${W}/lookup`]: {
    json: {
      items: kinds.map((kind) => ({
        id: kind === "table" ? "tbl_order" : `x_${kind}`,
        kind,
        full_name: "main.sales.order",
      })),
    },
  },
});

async function open(page: Page, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto("/w/acme/settings/tags/tag_level");
  await stubs.settled();
  return stubs;
}
const sentTo = (stubs: Awaited<ReturnType<typeof open>>, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);
const rows = (page: Page) => page.getByRole("region", { name: "Data with the tag" }).getByRole("row");
const row = (page: Page, name: string) => rows(page).filter({ hasText: name });
const more = (page: Page, place: string) => page.getByRole("button", { name: `More actions: ${place}` });
async function choose(page: Page, place: string, item: string) {
  await more(page, place).click();
  await page.getByRole("menuitem", { name: item }).click();
}
async function assigning(page: Page) {
  await page.getByRole("button", { name: "Put on data" }).click();
  const form = page.getByRole("dialog", { name: "Put sensitivity on data" });
  await expect(form.getByRole("textbox", { name: "Name" })).toBeFocused();
  return { form, submit: () => form.getByRole("button", { name: "Put on data" }).click() };
}

test("a tag's key leads to its page, which shows its values, owner and the data it is on", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page);
  await page.goto("/w/acme/settings/tags");
  await page.getByRole("link", { name: "sensitivity" }).click();
  await stubs.settled();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("sensitivity");
  await expect(page.getByText("Owner: Asha Rao")).toBeVisible();
  await expect(page.getByRole("list", { name: "Allowed values" }).getByRole("listitem")).toHaveCount(3);
  const order = row(page, "order").getByRole("cell");
  await expect(order.nth(0)).toContainText("Table");
  await expect(order.nth(1)).toHaveText("All of it");
  await expect(order.nth(2)).toHaveText("internal");
  await expect(order.nth(3)).toHaveText("Asha Rao");
  await expect(order.nth(4)).toHaveText("Nov 20, 2026");
  await expect(row(page, "people").getByRole("cell").nth(1)).toHaveText("email");
});

test("putting the tag on a column looks the name up and sends the column and value", async ({ page }) => {
  const stubs = await open(page, { ...lookup("table"), [`PUT ${ON_ORDER}`]: { json: { ...ORDER, column: "note" } } });
  const { form, submit } = await assigning(page);
  await form.getByRole("textbox", { name: "Name" }).fill(" main.sales.order ");
  await form.getByRole("textbox", { name: "Column (optional)" }).fill(" note ");
  await form.getByRole("combobox", { name: "Value" }).selectOption("internal");
  await submit();
  await expect(page.getByRole("status").getByText("sensitivity is on note in main.sales.order.")).toBeVisible();
  await expect(form).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Put on data" })).toBeFocused();
  expect(sentTo(stubs, "PUT", ON_ORDER).map((s) => s.request.postDataJSON())).toEqual([
    { column: "note", value: "internal" },
  ]);
  const asked = sentTo(stubs, "GET", `${W}/lookup`)[0];
  expect(new URL(asked?.request.url() ?? "").searchParams.get("name")).toBe("main.sales.order");
});

test("the form names what is wrong and sends nothing", async ({ page }) => {
  const overrides: Overrides = { [`GET ${W}/lookup`]: { status: 404, json: ERROR("not_found") } };
  const stubs = await open(page, overrides);
  const { form, submit } = await assigning(page);
  await submit();
  await expect(form.getByText("Type the full name of the data.")).toBeVisible();
  await expect(form.getByText("Choose one of the tag's values.")).toBeVisible();
  await expect(form.getByRole("textbox", { name: "Name" })).toBeFocused();
  expect(sentTo(stubs, "GET", `${W}/lookup`)).toHaveLength(0);

  await form.getByRole("textbox", { name: "Name" }).fill("main.sales.order");
  await form.getByRole("combobox", { name: "Value" }).selectOption("public");
  await submit();
  await expect(form.getByText("Nothing with this name can take a tag")).toBeVisible();
  await expect(form.getByRole("textbox", { name: "Name" })).toBeFocused();

  Object.assign(overrides, lookup("function"));
  await submit();
  await expect(form.getByText("Nothing with this name can take a tag")).toBeVisible();

  overrides[`GET ${W}/lookup`] = { status: 500, json: ERROR("internal") };
  await submit();
  await expect(form.getByText("The name could not be looked up")).toBeVisible();
  expect(stubs.sent.filter((s) => s.method === "PUT")).toHaveLength(0);
});

test("a name of two things asks which, and a volume takes no column", async ({ page }) => {
  const path = `${W}/objects/volume/x_volume/tags/tag_level`;
  const stubs = await open(page, { ...lookup("table", "volume"), [`PUT ${path}`]: { json: ORDER } });
  const { form, submit } = await assigning(page);
  await form.getByRole("textbox", { name: "Name" }).fill("main.sales.order");
  await form.getByRole("textbox", { name: "Column (optional)" }).fill("note");
  await form.getByRole("combobox", { name: "Value" }).selectOption("public");
  await submit();
  await expect(form.getByRole("combobox", { name: "Which one?" })).toBeFocused();
  await form.getByRole("combobox", { name: "Which one?" }).selectOption({ label: "Volume" });
  await submit();
  await expect(form.getByText("This kind of data has no columns.")).toBeVisible();
  await form.getByRole("textbox", { name: "Column (optional)" }).fill("");
  await submit();
  await expect(page.getByRole("status").getByText("sensitivity is on main.sales.order.")).toBeVisible();
  expect(sentTo(stubs, "PUT", path).map((s) => s.request.postDataJSON())).toEqual([{ value: "public" }]);
});

for (const [status, text] of [
  [403, "the right to manage that data"],
  [404, "does not exist any more"],
  [502, "may or may not be on the data"],
] as const)
  test(`a ${status} to putting it on is said, the form is kept and the list read again`, async ({ page }) => {
    const stubs = await open(page, { ...lookup("table"), [`PUT ${ON_ORDER}`]: { status, json: ERROR("x") } });
    const before = sentTo(stubs, "GET", LIST).length;
    const { form, submit } = await assigning(page);
    await form.getByRole("textbox", { name: "Name" }).fill("main.sales.order");
    await form.getByRole("combobox", { name: "Value" }).selectOption("public");
    await submit();
    await expect(form.getByRole("alert")).toContainText(text);
    await expect(form.getByRole("textbox", { name: "Name" })).toHaveValue("main.sales.order");
    await expect.poll(() => sentTo(stubs, "GET", LIST).length).toBeGreaterThan(before);
  });

test("Change value keeps the object and its column", async ({ page }) => {
  const path = `${W}/objects/view/tbl_people/tags/tag_level`;
  const stubs = await open(page, { [`PUT ${path}`]: { json: { ...EMAIL, value: "internal" } } });
  const button = more(page, "email in people");
  await choose(page, "email in people", "Change value");
  const form = page.getByRole("dialog", { name: "Change the value on email in people" });
  await expect(form.getByRole("combobox", { name: "Value" })).toBeFocused();
  await expect(form.getByRole("combobox", { name: "Value" })).toHaveValue("personal data");
  await expect(form.getByRole("textbox")).toHaveCount(0);
  await form.getByRole("combobox", { name: "Value" }).selectOption("internal");
  await form.getByRole("button", { name: "Save value" }).click();
  await expect(page.getByRole("status").getByText("email in people now has the value internal.")).toBeVisible();
  await expect(button).toBeFocused();
  expect(sentTo(stubs, "PUT", path).map((s) => s.request.postDataJSON())).toEqual([
    { column: "email", value: "internal" },
  ]);
  expect(sentTo(stubs, "GET", `${W}/lookup`)).toHaveLength(0);
});

test("Take off asks first, sends the column, and counts one already off as done", async ({ page }) => {
  const path = `${W}/objects/view/tbl_people/tags/tag_level`;
  const overrides: Overrides = { [`DELETE ${path}`]: { status: 403, json: ERROR("permission_denied") } };
  const stubs = await open(page, overrides);
  const remove = async (fits = false) => {
    await choose(page, "email in people", "Take off");
    const dialog = page.getByRole("dialog", { name: "Take sensitivity off email in people?" });
    await expect(dialog).toContainText("stop covering this data");
    if (fits) await fitsEverywhere(page, dialog, { modal: true });
    await dialog.getByRole("button", { name: "Take off" }).click();
    await expect(dialog).toBeHidden();
  };
  await remove(true);
  await expect(page.getByRole("main").getByRole("alert")).toContainText("the right to manage that data");
  await expect(row(page, "people")).toBeVisible();

  overrides[`DELETE ${path}`] = { status: 404, json: ERROR("not_found") };
  overrides[`GET ${LIST}`] = { json: { items: [ORDER] } };
  await remove();
  await expect(page.getByRole("status").getByText("Took sensitivity off email in people.")).toBeVisible();
  await expect(row(page, "people")).toHaveCount(0);
  const sent = sentTo(stubs, "DELETE", path);
  expect(sent).toHaveLength(2);
  expect(new URL(sent[0]?.request.url() ?? "").searchParams.get("column")).toBe("email");
});

test("a place taken off by someone else while its form is open is said, and the draft kept", async ({ page }) => {
  const overrides: Overrides = {};
  await runningClock(page);
  const stubs = await stubApi(page, overrides);
  await page.goto("/w/acme/settings/tags/tag_level");
  await stubs.settled();
  await choose(page, "email in people", "Change value");
  const form = page.getByRole("dialog");
  await form.getByRole("combobox", { name: "Value" }).selectOption("public");
  overrides[`GET ${LIST}`] = { json: { items: [ORDER] } };
  await nextPoll(page);
  await expect(form.getByRole("alert")).toContainText("Someone took the tag off email in people");
  await expect(form.getByRole("combobox", { name: "Value" })).toHaveValue("public");
});

test("a tag without values has no value to choose or change", async ({ page }) => {
  await open(page, {
    [`GET ${W}/tags/tag_level`]: { json: { ...TAGS.items[1], id: "tag_level" } },
    [`GET ${LIST}`]: { json: { items: [{ ...ORDER, key: "reviewed", value: undefined }] } },
  });
  await expect(row(page, "order").getByRole("cell").nth(2)).toHaveText("None");
  await page.getByRole("button", { name: "More actions: order" }).click();
  await expect(page.getByRole("menuitem")).toHaveText(["Take off"]);
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: "Put on data" }).click();
  await expect(page.getByRole("dialog").getByRole("combobox")).toHaveCount(0);
});

test("a reserved tag's page offers no action", async ({ page }) => {
  await open(page, { [`GET ${W}/tags/tag_level`]: { json: { ...TAGS.items[0], key: "krishiv.certification" } } });
  await expect(page.getByText("This tag is reserved.")).toBeVisible();
  await expect(row(page, "order")).toBeVisible();
  await expect(page.getByRole("button", { name: /^(Put on data|More actions)/ })).toHaveCount(0);
});

test("no data, a list that stops early, more of it, and no such tag are said", async ({ page }) => {
  const overrides: Overrides = { [`GET ${LIST}`]: { json: { items: [] } } };
  await open(page, overrides);
  await expect(page.getByText("Not on any data you can see")).toBeVisible();
  overrides[`GET ${LIST}`] = { json: { items: [ORDER], next_page_token: "p2" } };
  await page.reload();
  await expect(row(page, "order")).toBeVisible();
  overrides[`GET ${LIST}`] = { json: { items: [EMAIL], truncated: true } };
  await page.getByRole("button", { name: "Show more data" }).click();
  await expect(page.getByText("The list stops here.")).toBeVisible();
  await expect(rows(page)).toHaveCount(3);
  overrides[`GET ${W}/tags/tag_level`] = { status: 404, json: ERROR("not_found") };
  await page.reload();
  await expect(page.getByText("No such tag")).toBeVisible();
});

test("the page and its form fit every width, in light and dark", async ({ page }) => {
  test.slow();
  const long = "a_very_long_object_name_without_any_break_".repeat(3);
  await open(page, { [`GET ${LIST}`]: { json: { items: [ORDER, { ...EMAIL, name: long }] } } });
  await fitsEverywhere(page, page.getByRole("main"));
  const { form, submit } = await assigning(page);
  await submit();
  await fitsEverywhere(page, form, { modal: true });
});

test.describe("where views are built on the data", () => {
  const ASK = `${W}/tags/tag_level/affected-views`;
  const WOULD = { ...NOTHING_AFFECTED, count: 1, views: [{ table: "t1", name: "main.sales.orders_by_day" }] };

  test("putting the tag on names them first, and an edit asks again", async ({ page }) => {
    const stubs = await open(page, {
      ...lookup("table"),
      [`POST ${ASK}`]: { json: WOULD },
      [`PUT ${ON_ORDER}`]: { json: ORDER },
    });
    const { form, submit } = await assigning(page);
    await form.getByRole("textbox", { name: "Name" }).fill("main.sales.order");
    await form.getByRole("combobox", { name: "Value" }).selectOption("public");
    await submit();
    const proceed = form.getByRole("button", { name: "Continue" });
    await expect(form.getByRole("list", { name: "Views to be blocked" })).toContainText("main.sales.orders_by_day");
    await form.getByRole("combobox", { name: "Value" }).selectOption("internal");
    await expect(proceed).toHaveCount(0);
    await submit();
    await proceed.click();
    await expect(form).toHaveCount(0);
    const object = "table/tbl_order";
    expect(sentTo(stubs, "POST", ASK).map((s) => s.request.postDataJSON())).toEqual([
      { change: "assign", object, value: "public" },
      { change: "assign", object, value: "internal" },
    ]);
    expect(sentTo(stubs, "PUT", ON_ORDER).map((s) => s.request.postDataJSON())).toEqual([{ value: "internal" }]);
  });

  test("taking it off names them first, and a closed question starts over", async ({ page }) => {
    const path = `${W}/objects/view/tbl_people/tags/tag_level`;
    const stubs = await open(page, { [`POST ${ASK}`]: { json: WOULD }, [`DELETE ${path}`]: { status: 204 } });
    const dialog = page.getByRole("dialog", { name: "Take sensitivity off email in people?" });
    await choose(page, "email in people", "Take off");
    await dialog.getByRole("button", { name: "Take off" }).click();
    await expect(dialog.getByRole("alert")).toContainText("This blocks 1 view");
    await fitsEverywhere(page, dialog, { modal: true });
    await page.keyboard.press("Escape");
    await expect(dialog).toBeHidden();
    await choose(page, "email in people", "Take off");
    await expect(dialog.getByRole("alert")).toHaveCount(0);
    await dialog.getByRole("button", { name: "Take off" }).click();
    expect(sentTo(stubs, "DELETE", path)).toHaveLength(0);
    await dialog.getByRole("button", { name: "Continue" }).click();
    await expect(page.getByRole("status").getByText("Took sensitivity off email in people.")).toBeVisible();
    expect(sentTo(stubs, "POST", ASK)[0]?.request.postDataJSON()).toEqual({
      change: "unassign",
      object: "view/tbl_people",
      column: "email",
    });
    expect(sentTo(stubs, "DELETE", path)).toHaveLength(1);
  });
});
