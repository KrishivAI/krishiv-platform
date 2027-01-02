// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The row filters and column masks on a governed tag's page: the list, what creating and deleting one sends, what the
// server finds wrong, refusals, tags that take none, and every width.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { NOTHING_AFFECTED, NOW, stubApi, TAG_POLICIES, TAGS, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const LIST = `${W}/tags/tag_level/policies`;
const [MASK, ROWS] = TAG_POLICIES.items;

async function open(page: Page, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto("/w/acme/settings/tags/tag_level");
  await stubs.settled();
  return stubs;
}
type Stubs = Awaited<ReturnType<typeof open>>;
const sentTo = (stubs: Stubs, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);
const rows = (page: Page) => page.getByRole("region", { name: "Policies of the tag" }).getByRole("row");
const newPolicy = (page: Page) => page.getByRole("button", { name: "New policy" });
async function creating(page: Page) {
  await newPolicy(page).click();
  const form = page.getByRole("dialog", { name: "New policy for sensitivity" });
  await expect(form).toBeVisible();
  return { form, submit: () => form.getByRole("button", { name: "Create policy" }).click() };
}
async function deleting(page: Page) {
  await page.getByRole("button", { name: "More actions: Column mask" }).click();
  await page.getByRole("menuitem", { name: "Delete" }).click();
  return page.getByRole("dialog", { name: "Delete this policy?" });
}

test("a tag's policies show what they do, for which value and whom they leave out", async ({ page }) => {
  await open(page);
  const mask = rows(page).nth(1).getByRole("cell");
  await expect(mask.nth(0)).toContainText("Column mask");
  await expect(mask.nth(0).getByRole("code")).toHaveText("concat(left(col, 2), '***')");
  await expect(mask.nth(1)).toHaveText("personal data");
  await expect(mask.nth(2)).toHaveText("analytics");
  await expect(mask.nth(3)).toHaveText("Asha Rao");
  await expect(mask.nth(4)).toHaveText("Nov 22, 2026");
  const filter = rows(page).nth(2).getByRole("cell");
  await expect(filter.nth(0)).toContainText("Row filter");
  await expect(filter.nth(1)).toHaveText("Every value");
  await expect(filter.nth(2)).toHaveText("None");
  await expect(page.getByText("refuses every read and every commit")).toBeVisible();
});

test("a mask is sent with its value and the teams left out", async ({ page }) => {
  const stubs = await open(page, { [`POST ${LIST}`]: { status: 201, json: MASK } });
  const { form, submit } = await creating(page);
  await expect(form.getByText("refuses every read and every commit")).toBeVisible();
  await form.getByRole("combobox", { name: "For the value" }).selectOption("personal data");
  await form.getByRole("textbox", { name: "Value to show" }).fill("left(col, 2)");
  await form.getByRole("checkbox", { name: "analytics" }).check();
  await submit();
  await expect(page.getByRole("status").getByText("The policy was created.")).toBeVisible();
  await expect(form).toHaveCount(0);
  await expect(newPolicy(page)).toBeFocused();
  expect(sentTo(stubs, "POST", LIST).map((s) => s.request.postDataJSON())).toEqual([
    {
      kind: "mask",
      value: "personal data",
      expression: "left(col, 2)",
      except_teams: ["team_01jde6x3rgf8xsrbaebxn7q36c"],
    },
  ]);
});

test("a row filter for every value sends no value and no teams", async ({ page }) => {
  const stubs = await open(page, { [`POST ${LIST}`]: { status: 201, json: ROWS } });
  const { form, submit } = await creating(page);
  await form.getByRole("radio", { name: "Row filter" }).check();
  await form.getByRole("textbox", { name: "Show a row when" }).fill("region = 'EU'");
  await submit();
  await expect(form).toHaveCount(0);
  expect(sentTo(stubs, "POST", LIST).map((s) => s.request.postDataJSON())).toEqual([
    { kind: "row_filter", expression: "region = 'EU'" },
  ]);
});

test("an empty expression is not sent, and the server's problem stands at its field", async ({ page }) => {
  const invalid = ERROR("invalid_request");
  const details = [{ field: "expression", problem: "at character 6: a subquery is not allowed" }];
  const stubs = await open(page, {
    [`POST ${LIST}`]: { status: 400, json: { ...invalid, error: { ...invalid.error, details } } },
  });
  const { form, submit } = await creating(page);
  const expression = form.getByRole("textbox", { name: "Value to show" });
  await submit();
  await expect(form.getByText("Write the SQL expression.")).toBeVisible();
  await expect(expression).toBeFocused();
  expect(sentTo(stubs, "POST", LIST)).toHaveLength(0);
  await expression.fill("left((select 1), 2)");
  await submit();
  await expect(form.getByText("at character 6: a subquery is not allowed")).toBeVisible();
  await expect(expression).toBeFocused();
  await expect(expression).toHaveValue("left((select 1), 2)");
  await expect(form.getByRole("alert")).toHaveCount(0);
});

test("a refusal and a lost answer are said in the form", async ({ page }) => {
  const overrides: Overrides = { [`POST ${LIST}`]: { status: 403, json: ERROR("forbidden") } };
  await open(page, overrides);
  const { form, submit } = await creating(page);
  await form.getByRole("textbox", { name: "Value to show" }).fill("col");
  await submit();
  await expect(form.getByRole("alert")).toContainText("That takes MANAGE on the tag.");
  overrides[`POST ${LIST}`] = { status: 502, json: ERROR("internal") };
  await submit();
  await expect(form.getByRole("alert")).toContainText("may have been created");
});

test("deleting a policy asks first, and one that is already gone counts as deleted", async ({ page }) => {
  const path = `${LIST}/${MASK.id}`;
  const overrides: Overrides = { [`DELETE ${path}`]: { status: 403, json: ERROR("forbidden") } };
  const stubs = await open(page, overrides);
  const asked = await deleting(page);
  await expect(asked).toContainText("Columns with the tag sensitivity are no longer masked by this expression:");
  await expect(asked).toContainText(MASK.expression);
  expect(sentTo(stubs, "DELETE", path)).toHaveLength(0);
  await asked.getByRole("button", { name: "Delete" }).click();
  await expect(page.getByRole("alert")).toContainText("You may not change the policies of sensitivity.");
  // A refusal reads the list again: the row must stay until the second delete is asked for.
  await stubs.idle();
  const again = await deleting(page);
  overrides[`DELETE ${path}`] = { status: 404, json: ERROR("not_found") };
  overrides[`GET ${LIST}`] = { json: { items: [ROWS] } };
  await again.getByRole("button", { name: "Delete" }).click();
  await expect(page.getByRole("status").getByText("The policy was deleted.")).toBeVisible();
  await expect(rows(page)).toHaveCount(2);
  await expect(newPolicy(page)).toBeFocused();
  expect(sentTo(stubs, "DELETE", path)).toHaveLength(2);
});

test("a tag without values has no value to choose, and a reserved tag takes no policy", async ({ page }) => {
  const overrides: Overrides = {
    [`GET ${W}/tags/tag_level`]: { json: { ...TAGS.items[1], id: "tag_level" } },
    [`GET ${LIST}`]: { json: { items: [] } },
  };
  await open(page, overrides);
  await expect(page.getByText("No policies")).toBeVisible();
  await newPolicy(page).click();
  await expect(page.getByRole("dialog").getByRole("radio")).toHaveCount(2);
  await expect(page.getByRole("dialog").getByRole("combobox")).toHaveCount(0);
  overrides[`GET ${W}/tags/tag_level`] = { json: { ...TAGS.items[0], key: "krishiv.certification" } };
  overrides[`GET ${LIST}`] = { json: TAG_POLICIES };
  await page.reload();
  await expect(rows(page)).toHaveCount(3);
  await expect(newPolicy(page)).toHaveCount(0);
  await expect(page.getByRole("button", { name: /^More actions/ })).toHaveCount(0);
});

test("a list that cannot be read is said, and more of a long one is asked for", async ({ page }) => {
  const overrides: Overrides = { [`GET ${LIST}`]: { status: 403, json: ERROR("forbidden") } };
  await open(page, overrides);
  await expect(page.getByRole("heading", { name: "Row filters and column masks" })).toBeVisible();
  await expect(rows(page)).toHaveCount(0);
  overrides[`GET ${LIST}`] = { json: { items: [MASK], next_page_token: "p2" } };
  await page.reload();
  await expect(rows(page)).toHaveCount(2);
  overrides[`GET ${LIST}`] = { json: { items: [ROWS] } };
  await page.getByRole("button", { name: "Show more policies" }).click();
  await expect(rows(page)).toHaveCount(3);
});

test("the policies and the form fit every width, in light and dark", async ({ page }) => {
  test.slow();
  const long = "a_very_long_function_name_without_any_break_".repeat(3);
  await open(page, { [`GET ${LIST}`]: { json: { items: [{ ...MASK, expression: `${long}(col)` }, ROWS] } } });
  await fitsEverywhere(page, page.getByRole("main"));
  const { form, submit } = await creating(page);
  await submit();
  await fitsEverywhere(page, form, { modal: true });
});

test.describe("a policy on data that views are built on", () => {
  const ASK = `${W}/tags/tag_level/affected-views`;
  const WOULD = {
    ...NOTHING_AFFECTED,
    count: 3,
    views: [
      { table: "t1", name: "main.sales.orders_by_day" },
      { table: "t2", name: "main.sales.a_rather_long_name_of_a_view_of_orders_by_region_and_month" },
    ],
    uncovered_count: 1,
    uncovered: [{ table: "t3", name: "main.sales.orders_staging" }],
  };
  const proceed = (form: ReturnType<Page["getByRole"]>) => form.getByRole("button", { name: "Continue" });

  test("names them first, and is created when it is sent again", async ({ page }) => {
    const stubs = await open(page, { [`POST ${ASK}`]: { json: WOULD }, [`POST ${LIST}`]: { status: 201, json: MASK } });
    const { form, submit } = await creating(page);
    await form.getByRole("textbox", { name: "Value to show" }).fill("left(col, 2)");
    await submit();
    await expect(form.getByRole("alert")).toContainText("This blocks 3 views");
    await expect(form.getByRole("alert")).toContainText("up to 15 minutes");
    const views = form.getByRole("list", { name: "Views to be blocked" }).getByRole("listitem");
    await expect(views).toHaveText([WOULD.views[0]!.name, WOULD.views[1]!.name, "and 1 more that is not listed here"]);
    await expect(form.getByRole("list", { name: "Tables not covered" })).toContainText("main.sales.orders_staging");
    expect(sentTo(stubs, "POST", LIST)).toHaveLength(0);
    await fitsEverywhere(page, form, { modal: true });
    // A long name wraps: the form scrolls down and never to the side.
    await page.setViewportSize({ width: 360, height: 780 });
    expect(await views.nth(1).evaluate((li) => li.scrollWidth - li.clientWidth)).toBeLessThanOrEqual(0);
    await proceed(form).click();
    await expect(form).toHaveCount(0);
    const policy = { kind: "mask", expression: "left(col, 2)" };
    expect(sentTo(stubs, "POST", ASK).map((s) => s.request.postDataJSON())).toEqual([
      { change: "create_policy", policy },
    ]);
    expect(sentTo(stubs, "POST", LIST).map((s) => s.request.postDataJSON())).toEqual([policy]);
  });

  test("an edit asks again, about the policy as it is now", async ({ page }) => {
    const stubs = await open(page, { [`POST ${ASK}`]: { json: WOULD } });
    const { form, submit } = await creating(page);
    await form.getByRole("textbox", { name: "Value to show" }).fill("left(col, 2)");
    await submit();
    await expect(proceed(form)).toBeVisible();
    await form.getByRole("textbox", { name: "Value to show" }).fill("left(col, 1)");
    await expect(proceed(form)).toHaveCount(0);
    await submit();
    await expect(proceed(form)).toBeVisible();
    expect(sentTo(stubs, "POST", ASK)).toHaveLength(2);
    expect(sentTo(stubs, "POST", LIST)).toHaveLength(0);
  });

  test("a refusal says what to do first", async ({ page }) => {
    const hint = "Deploy or run the pipelines that read it once more and try again.";
    const error = { error: { ...ERROR("KRISHIV_CONFLICT").error, hint } };
    const stubs = await open(page, { [`POST ${ASK}`]: { status: 409, json: error } });
    const { form, submit } = await creating(page);
    await form.getByRole("textbox", { name: "Value to show" }).fill("left(col, 2)");
    await submit();
    await expect(form.getByRole("alert")).toContainText(`not created: refused ${hint}`);
    expect(sentTo(stubs, "POST", LIST)).toHaveLength(0);
    await fitsEverywhere(page, form, { modal: true });
  });

  test("a question without an answer changes nothing and says so", async ({ page }) => {
    const stubs = await open(page, { [`POST ${ASK}`]: { status: 502, json: ERROR("x") } });
    const { form, submit } = await creating(page);
    await form.getByRole("textbox", { name: "Value to show" }).fill("left(col, 2)");
    await submit();
    await expect(form.getByRole("alert")).toContainText("nothing was changed");
    expect(sentTo(stubs, "POST", LIST)).toHaveLength(0);
  });
});
