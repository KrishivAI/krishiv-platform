// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// DB2-4: the alert pages: the list, one alert with its evaluations and the text it runs, and the form that makes and
// changes one, with each refusal it can meet.
import { expect, test, type Page } from "@playwright/test";
import { ALERTS, alertPages, DOCUMENT, EVENTS, held, LATE, LATE_PAGE, QUERY, query, text, WS } from "./alerts-stubs";
import { MEERA } from "./dashboards-stubs";
import { CAPABILITIES, NOW, stubApi, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const ONE = `${WS}/alerts/${LATE}`;
const refusal = (status: number, code: string, more: object = {}) => ({
  status,
  json: { error: { code: "conflict", class: code, message: "refused", ...more } },
});

async function open(page: Page, path: string, overrides: Overrides = alertPages()) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  const sent = (method: string, to: string) =>
    stubs.sent
      .filter((s) => s.path === to && s.request.method() === method)
      .map((s) => ({ match: s.request.headers()["if-match"], url: s.request.url(), body: s.request.postData() }));
  const bodies = (method: string, to: string) => sent(method, to).map((s) => JSON.parse(s.body ?? "null") as unknown);
  return { sent, bodies };
}
const title = (page: Page, name: string) => page.getByRole("heading", { level: 1, name });
const alertRows = (page: Page) => page.locator("li.k-item");
/** Each alert, and each finding on a table; a finding of an alert is the alert's own row. */
const ALL_ROWS = ALERTS.length + EVENTS.filter((e) => e.subject_kind === "table").length;
const more = (page: Page) => page.locator("summary").filter({ hasText: "More options" });
const save = (page: Page) => page.getByRole("button", { name: "Save", exact: true });
const create = (page: Page) => page.getByRole("button", { name: "Create alert" });

test("the list has the alerts with a problem by their time, and the others below", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await open(page, "/w/acme/alerts");
  await expect(title(page, "Activity")).toBeVisible();
  await expect(
    page.getByRole("navigation", { name: "Activity" }).getByRole("link", { name: "Alerts" }),
  ).toHaveAttribute("aria-current", "page");
  const row = (name: string) => alertRows(page).filter({ hasText: name });
  await expect(row("Late orders")).toContainText("Alert, the highest late");
  await expect(row("Refunds above the limit")).toContainText("Alert, the last check failed");
  await expect(row("No orders from a shop")).toContainText("Alert, the query gave no data");
  const quiet = page.getByRole("region", { name: "No problem now" });
  await expect(quiet.getByRole("listitem")).toHaveCount(3);
  await expect(quiet).toContainText("Empty shops");
  await expect(row("New customers")).toContainText("Not checked yet");
  await expect(row("Stock below ten")).toContainText("Off");
  await expect(alertRows(page)).toHaveCount(ALL_ROWS);

  await row("Late orders").getByRole("button").click();
  const side = page.getByRole("complementary", { name: "Alert" });
  await expect(side).toContainText("Late orders");
  await side.getByRole("link", { name: "All checks of this alert" }).click();
  await expect(page).toHaveURL(LATE_PAGE);
});

test("a person who may create alerts is offered one, in a window", async ({ page }) => {
  await open(page, "/w/acme/alerts");
  await page.getByRole("button", { name: "New alert" }).click();
  const window = page.getByRole("dialog", { name: "New alert" });
  await expect(window).toBeVisible();
  await fitsEverywhere(page, window, { modal: true });
  await page.keyboard.press("Escape");
  await expect(window).toHaveCount(0);
  await expect(page.getByRole("button", { name: "New alert" })).toBeFocused();
});

test("a person who may not create alerts is offered none, and the form's page says why", async ({ page }) => {
  await open(page, "/w/acme/alerts", {
    ...alertPages(),
    [`GET ${WS}/me/capabilities`]: {
      json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, alert: [] }, pages: [...CAPABILITIES.pages, "alerts"] },
    },
  });
  await expect(alertRows(page)).toHaveCount(ALL_ROWS);
  await expect(page.getByRole("button", { name: "New alert" })).toHaveCount(0);
  await page.goto("/w/acme/alerts/new");
  await expect(page.getByText("You cannot create alerts in this workspace.")).toBeVisible();
  await expect(create(page)).toHaveCount(0);
});

test("every alert page says that alerts send no messages yet", async ({ page }) => {
  await open(page, "/w/acme/alerts");
  const said = page.getByText("Alerts do not send messages yet.");
  for (const path of ["/w/acme/alerts", "/w/acme/alerts/new", LATE_PAGE, `${LATE_PAGE}/edit`]) {
    await page.goto(path);
    await expect(said, path).toBeVisible();
  }
});

test("a link to the caller's own alerts, and a way back when none is", async ({ page }) => {
  const overrides: Overrides = { ...alertPages(), [`GET ${WS}/alerts`]: { json: { items: [] } } };
  const { sent } = await open(page, "/w/acme/alerts?owner=me", overrides);
  await expect(page.getByRole("heading", { name: "Nothing found" })).toBeVisible();
  expect(sent("GET", `${WS}/alerts`).at(-1)?.url).toContain("created_by=me");
  overrides[`GET ${WS}/alerts`] = { json: { items: ALERTS } };
  await page.getByRole("button", { name: "Remove the filter: Only mine" }).click();
  await expect(page).toHaveURL("/w/acme/alerts");
  await expect(alertRows(page)).toHaveCount(ALL_ROWS);
});

test("a workspace without alerts, and an alert that is not there", async ({ page }) => {
  const none = { json: { items: [] } };
  await open(page, "/w/acme/alerts", {
    ...alertPages(),
    [`GET ${WS}/alerts`]: none,
    [`GET ${WS}/alert-events`]: none,
  });
  await expect(page.getByText("No alerts yet")).toBeVisible();
  await page.goto("/w/acme/alerts/alr_gone");
  await expect(page.getByText("No such alert")).toBeVisible();
});

test("an alert that is off keeps no compute running", async ({ page }) => {
  await open(page, LATE_PAGE, alertPages({ enabled: false }));
  const cost = page.getByRole("region", { name: "What it runs on" });
  await expect(cost).toContainText("It stops again after");
  await expect(cost).not.toContainText("keeps the compute running");
});

test("an alert says its condition, what it runs, what that costs and how it went", async ({ page }) => {
  await open(page, LATE_PAGE);
  await expect(title(page, "Late orders")).toBeVisible();
  const condition = page.getByRole("region", { name: "Condition" });
  await expect(condition).toContainText("Triggers when the highest value of late is above 100.");
  await expect(condition).toContainText("Every 5 minutes");
  await expect(condition).toContainText("The condition has held for 10 minutes");
  await expect(condition).toContainText("A panel of sales");
  await expect(page.getByRole("region", { name: "Query", exact: true }).last()).toContainText("FROM sales.orders");
  const cost = page.getByRole("region", { name: "What it runs on" });
  await expect(cost).toContainText("Each evaluation runs the query on the compute etl-m.");
  await expect(cost).toContainText("the evaluation starts it");
  await expect(cost).toContainText("so it keeps the compute running");
  const strip = page.getByRole("list", { name: "Recent evaluations, newest first" });
  await expect(strip.getByRole("listitem")).toHaveCount(20);
  const table = page.getByRole("region", { name: "Evaluations", exact: true }).last();
  await expect(table.getByRole("row")).toHaveCount(11);
  await expect(table.getByRole("row").nth(1)).toContainText("120");
  await expect(table).toContainText("The result has no such column");
  await expect(table.getByRole("link", { name: "Open" }).first()).toHaveAttribute("href", "/w/acme/queries/st-0");
  await table.getByRole("button", { name: "Show more" }).click();
  await expect(table.getByRole("row")).toHaveCount(21);
  await expect(table.getByRole("button", { name: "Show more" })).toHaveCount(0);
});

test("a saved query that changed since is compared with the copy, and one that is gone is said", async ({ page }) => {
  const overrides = alertPages({ query_changed: true }, 3);
  await open(page, LATE_PAGE, overrides);
  await expect(page.getByText("Late orders by customer has changed since this alert was saved.")).toBeVisible();
  await expect(page.getByRole("heading", { name: "What changed in the query" })).toBeVisible();
  await expect(page.getByText("AND state <> 'cancelled'")).toBeVisible();
  overrides[`GET ${WS}/saved-queries`] = { json: { items: [] } };
  await page.reload();
  await expect(page.getByText("The saved query late_orders_by_customer was deleted")).toBeVisible();
});

test("evaluate now shows the answer and leaves the state; the fifth at once is refused", async ({ page }) => {
  const run = `POST ${ONE}:evaluate`;
  const overrides: Overrides = {
    ...alertPages(),
    [run]: {
      json: {
        id: "aev_now",
        state: "ok",
        alert_version: 3,
        started_at: NOW,
        ended_at: NOW,
        observed: 17,
      },
    },
  };
  await open(page, LATE_PAGE, overrides);
  const button = page.getByRole("button", { name: "Evaluate now" });
  await button.click();
  const answer = page.getByRole("status").filter({ hasText: "Evaluated just now" });
  await expect(answer).toContainText("Evaluated just now: OK");
  await expect(answer).toContainText("Observed: 17.");
  await expect(answer).toContainText("did not change the alert's state");
  overrides[run] = refusal(429, "KRISHIV_ALERT_EVALUATION_LIMIT_EXCEEDED");
  await button.click();
  await expect(page.getByRole("main").getByRole("alert")).toBeVisible();
});

test("turning off and on names the version read, and somebody else's change is read again", async ({ page }) => {
  const patch = `PATCH ${ONE}`;
  const off = held({ enabled: false, state: "pending", version: 4 });
  const overrides: Overrides = { ...alertPages(), [patch]: { json: off } };
  const { sent, bodies } = await open(page, LATE_PAGE, overrides);
  overrides[`GET ${ONE}`] = { json: off };
  await page.getByRole("button", { name: "Turn off" }).click();
  await expect(page.getByText("This alert is off, so it is not checked until you turn it on.")).toBeVisible();
  expect(bodies("PATCH", ONE)).toEqual([{ enabled: false }]);
  expect(sent("PATCH", ONE)[0]?.match).toContain("3");

  overrides[patch] = refusal(412, "PRECONDITION_FAILED");
  overrides[`GET ${ONE}`] = { json: held({ version: 5, document: { ...DOCUMENT, title: "Late, by Asha" } }) };
  await page.getByRole("button", { name: "Turn on" }).click();
  await expect(page.getByRole("alert").filter({ hasText: "Somebody changed this alert" })).toBeVisible();
  await expect(title(page, "Late, by Asha")).toBeVisible();
});

test("an alert that runs as somebody else cannot be turned on by the caller", async ({ page }) => {
  await open(page, LATE_PAGE, alertPages({ enabled: false, run_as: MEERA }));
  await expect(page.getByText("It runs with the rights of Meera Shah, so only they can turn it on.")).toBeVisible();
  await expect(page.getByRole("button", { name: "Turn on" })).toHaveCount(0);
});

test("somebody who may only read an alert gets no control the server would refuse", async ({ page }) => {
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  await open(page, LATE_PAGE, alertPages({ privileges: ["READ"] }));
  await expect(button("Evaluate now")).toBeVisible();
  await expect(button("Turn off")).toHaveCount(0);
  await expect(button("Delete")).toHaveCount(0);
  await expect(page.getByRole("link", { name: "Edit", exact: true })).toHaveCount(0);
  await page.goto(`${LATE_PAGE}/edit`);
  await expect(page.getByText("You cannot change this alert")).toBeVisible();
  await expect(save(page)).toHaveCount(0);
  await page.getByRole("link", { name: "Open the alert" }).click();
  await expect(page).toHaveURL(LATE_PAGE);
});

test("deleting asks first and goes back to the list", async ({ page }) => {
  const { sent } = await open(page, LATE_PAGE, { ...alertPages(), [`DELETE ${ONE}`]: { status: 204 } });
  await page.getByRole("button", { name: "Delete" }).click();
  const dialog = page.getByRole("dialog", { name: "Delete Late orders?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("The saved query stays.");
  await dialog.getByRole("button", { name: "Delete" }).click();
  await expect(page).toHaveURL("/w/acme/alerts");
  expect(sent("DELETE", ONE)[0]?.match).toContain("3");
});

test("a new alert: what is missing is named, then it is made of the text the form showed", async ({ page }) => {
  const overrides = alertPages();
  const { bodies } = await open(page, "/w/acme/alerts/new", overrides);
  await create(page).click();
  await expect(page.getByText("Give the alert a title.")).toBeVisible();
  await expect(page.getByText("Choose the query to run.")).toBeVisible();
  await expect(page.getByLabel("Title")).toBeFocused();
  expect(bodies("POST", `${WS}/alerts`)).toEqual([]);

  await page.getByLabel("Title").fill("Late orders");
  await expect(more(page)).toContainText("late_orders");
  await page.getByLabel("Saved query").selectOption({ label: "Late orders by customer" });
  await expect(page.getByRole("region", { name: "Text of Late orders by customer" })).toContainText("sales.orders");
  await page.getByRole("textbox", { name: "region", exact: true }).fill("EU");
  await page.getByLabel("Of the column").fill("late");
  await page.getByLabel("Limit").fill("many");
  await create(page).click();
  await expect(page.getByText("Write a number, such as 100 or -2.5.")).toBeVisible();
  await page.getByLabel("Limit").fill("100");
  await page.getByLabel("Evaluate every (minutes)").fill("5");
  const summary = page.getByRole("complementary", { name: "Summary" });
  await expect(summary).toContainText("Triggers when the first value of late is above 100.");
  await expect(summary).toContainText("Every 5 minutes");
  await expect(summary).toContainText("It runs as you, with your rights.");

  overrides[`POST ${WS}/alerts`] = refusal(409, "KRISHIV_OBJECT_NAME_TAKEN");
  await create(page).click();
  // The name is in the closed part: the refusal opens it and the field has the focus.
  await expect(page.getByText("Another alert has this name.")).toBeVisible();
  await expect(page.getByRole("textbox", { name: "Name", exact: true })).toBeFocused();
  overrides[`POST ${WS}/alerts`] = { status: 201, json: held({ version: 1 }) };
  await page.getByRole("textbox", { name: "Name", exact: true }).fill("late_orders_eu");
  await create(page).click();
  await expect(page).toHaveURL(LATE_PAGE);
  expect(bodies("POST", `${WS}/alerts`).at(-1)).toMatchObject({
    name: "late_orders_eu",
    saved_query_version: 2,
    document: {
      version: 1,
      title: "Late orders",
      saved_query: "late_orders_by_customer",
      parameters: { region: "EU" },
      condition: { type: "threshold", column: "late", operator: "gt", threshold: 100 },
      every_minutes: 5,
    },
  });
});

test("an alert on any row asks for no column", async ({ page }) => {
  await open(page, "/w/acme/alerts/new");
  await page.getByLabel("Trigger when", { exact: true }).selectOption({ label: "The query returns any row" });
  await expect(page.getByLabel("Of the column")).toHaveCount(0);
  await expect(page.getByLabel("Limit")).toHaveCount(0);
});

test("a wrong value under More options opens them and takes the focus", async ({ page }) => {
  await open(page, `${LATE_PAGE}/edit`);
  await more(page).click();
  const hold = page.getByLabel("Must hold for (minutes)");
  await hold.fill("soon");
  await more(page).click();
  await expect(hold).toBeHidden();
  await save(page).click();
  await expect(page.getByText("Write minutes from 0 to 1440.")).toBeVisible();
  await expect(hold).toBeFocused();
});

for (const width of [360, 768, 1280, 1920]) {
  test(`the alert form at ${width} px: the summary ${width < 1280 ? "is under" : "stands beside"} the fields`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 900 });
    await open(page, "/w/acme/alerts/new");
    const fields = await page.getByRole("region", { name: "Condition" }).boundingBox();
    const summary = await page.getByRole("complementary", { name: "Summary" }).boundingBox();
    if (!fields || !summary) throw new Error("the form is not drawn");
    if (width < 1280) expect(summary.y).toBeGreaterThan(fields.y + fields.height);
    else expect(summary.x).toBeGreaterThan(fields.x + fields.width);
    expect(fields.width).toBeLessThanOrEqual(720);
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
  });
}

test("without a saved query the form says where to save one", async ({ page }) => {
  await open(page, "/w/acme/alerts/new", { ...alertPages(), [`GET ${WS}/saved-queries`]: { json: { items: [] } } });
  await expect(page.getByText("There are no saved queries you can open.")).toBeVisible();
});

test("a query that changes while the form is open is shown before the alert takes it", async ({ page }) => {
  const overrides: Overrides = {
    ...alertPages(),
    [`PATCH ${ONE}`]: refusal(409, "KRISHIV_ALERT_QUERY_MOVED"),
  };
  const { bodies } = await open(page, `${LATE_PAGE}/edit`, overrides);
  await expect(title(page, "Edit Late orders")).toBeVisible();
  await page.getByLabel("Limit").fill("150");
  await more(page).click();
  await page.getByLabel("Note about this change").fill("Fewer calls at night");
  overrides[`GET ${WS}/saved-queries`] = { json: { items: [query(3)] } };
  overrides[`GET ${WS}/saved-queries/${QUERY}`] = { json: { ...query(3), document: text(3) } };
  await save(page).click();
  await expect(page.getByRole("alert").filter({ hasText: "was changed while you were here" })).toBeVisible();
  await expect(page.getByText("AND state <> 'cancelled'").first()).toBeVisible();
  overrides[`PATCH ${ONE}`] = { json: held({ version: 4, saved_query_version: 3 }) };
  await save(page).click();
  await expect(page).toHaveURL(LATE_PAGE);
  const [first, second] = bodies("PATCH", ONE);
  expect(first).toMatchObject({ saved_query_version: 2, note: "Fewer calls at night" });
  expect(second).toMatchObject({
    saved_query_version: 3,
    document: { condition: { threshold: 150 }, panel: DOCUMENT.panel },
  });
});

test("a save against somebody else's keeps what was typed and asks again", async ({ page }) => {
  const overrides: Overrides = { ...alertPages(), [`PATCH ${ONE}`]: refusal(412, "PRECONDITION_FAILED") };
  const { sent } = await open(page, `${LATE_PAGE}/edit`, overrides);
  await page.getByLabel("Title").fill("Late orders, all");
  overrides[`GET ${ONE}`] = { json: held({ version: 4 }) };
  await save(page).click();
  await expect(page.getByRole("alert").filter({ hasText: "Somebody saved version 4 of this alert" })).toBeVisible();
  await expect(page.getByLabel("Title")).toHaveValue("Late orders, all");
  overrides[`PATCH ${ONE}`] = { json: held({ version: 5 }) };
  await save(page).click();
  await expect(page).toHaveURL(LATE_PAGE);
  expect(sent("PATCH", ONE).map((s) => s.match?.replace(/\D/g, ""))).toEqual(["3", "4"]);
});
