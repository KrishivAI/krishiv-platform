// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Activity: one page with the tabs All, Queries, Runs, Alerts and Requests. Which tabs a person gets, that each has its
// own address, what All puts together, the search and its rows, and the runs of every job.
import { expect, test, type Page } from "@playwright/test";
import { ALERTS, alertPages, EVENTS, LATE, QUERY } from "./alerts-stubs";
import {
  ACCESS_REQUESTS_PAGE,
  followLink,
  CAPABILITIES,
  fullRun,
  JOB_RUNS,
  lookedUp,
  MONITORING_OVERRIDES,
  nextPoll,
  NOW,
  OBJECT_ORDER,
  queryRow,
  runningClock,
  stubApi,
  type Overrides,
} from "./stubs";
import { fitsEverywhere } from "./widths";

const WS = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const RUNS = `GET ${WS}/runs`;

const may = (...pages: string[]): Overrides => ({
  [`GET ${WS}/me/capabilities`]: { json: { ...CAPABILITIES, pages: ["home", ...pages] } },
});

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}
const tabs = (page: Page) => page.getByRole("navigation", { name: "Activity", exact: true });
const here = (page: Page) => tabs(page).locator("[aria-current=page]");

const region = (page: Page, name: string) => page.getByRole("region", { name, exact: true });
const row = (page: Page, text: string | RegExp) => page.locator("li.k-item").filter({ hasText: text });
/** The person returns to the page after a while: it reads again what it shows. */
async function comeBack(page: Page) {
  await nextPoll(page);
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange", { bubbles: true })));
}
const wide = (page: Page) => page.setViewportSize({ width: 1440, height: 900 });

test("one heading and the tabs a person may see; the tab is the address and Back returns", async ({ page }) => {
  await open(page, "/w/acme/activity", {
    ...MONITORING_OVERRIDES,
    ...alertPages(),
    ...may("queries", "alerts", "monitoring"),
  });
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Activity");
  await expect(tabs(page).getByRole("link")).toHaveText(["All", "Queries", "Alerts", "Requests"]);
  await expect(here(page)).toHaveText("All");
  await tabs(page).getByRole("link", { name: "Alerts" }).click();
  await expect(page).toHaveURL("/w/acme/alerts");
  await expect(here(page)).toHaveText("Alerts");
  await expect(page.getByRole("heading", { level: 1 })).toHaveCount(1);
  await page.goBack();
  await expect(page).toHaveURL("/w/acme/activity");
  await expect(here(page)).toHaveText("All");

  // How the system is, is no tab: it is behind "…", for whoever may see it.
  await page.getByRole("button", { name: "More actions: Activity" }).click();
  await page.getByRole("menuitem", { name: "Health" }).click();
  await expect(page).toHaveURL("/w/acme/monitoring");
});

test("without the right to see the health there is no menu for it", async ({ page }) => {
  await open(page, "/w/acme/activity", { ...alertPages(), ...may("alerts") });
  await expect(tabs(page).getByRole("link")).toHaveText(["All", "Alerts", "Requests"]);
  await expect(page.getByRole("button", { name: /^More actions/ })).toHaveCount(0);
});

test("a person with no rights here has the requests, which everybody has", async ({ page }) => {
  await open(page, "/w/acme/activity", may());
  await expect(page).toHaveURL(/tab=requests/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Requests");
  await expect(tabs(page)).toHaveCount(0);
});

test("All puts queries, runs, alerts and requests together: what runs now, then by day", async ({ page }) => {
  await wide(page);
  await open(page, "/w/acme/activity", {
    ...alertPages(),
    [RUNS]: { json: JOB_RUNS },
    ...may("queries", "jobs", "alerts"),
  });
  await expect(region(page, "Running now")).toContainText("percentile");
  await expect(region(page, "Today")).toContainText("Which devices reported late yesterday?");
  await expect(region(page, "Today")).toContainText("Late orders");
  // An alert without a problem did not happen: it is on its own tab only.
  await expect(row(page, "Empty shops")).toHaveCount(0);
  // The newest first, as the headings say.
  const heads = await page.locator(".ac-section h2").allTextContents();
  expect(heads.indexOf("Running now")).toBeLessThan(heads.indexOf("Today"));
});

test("what Krishiv found on the tables stands with the alerts, and leads to the table", async ({ page }) => {
  await wide(page);
  await open(page, "/w/acme/alerts", {
    ...alertPages(),
    ...may("alerts", "catalog"),
    ...lookedUp("tbl_parcels", "table", "main.sales.parcels"),
  });
  const today = region(page, "Today");
  await expect(today.locator("li.k-item")).toContainText([
    "Late orders",
    "No new data, usually every 1 hour",
    "Went from 48,200 to 1,150 rows",
  ]);
  const before = region(page, "Yesterday");
  // A table the person may not see has no name and leads nowhere; one that is over says so.
  const unseen = before.locator("li.k-item").filter({ hasText: "A table you cannot see" });
  await expect(unseen).toContainText("No new data, later than usual");
  await expect(unseen.locator("a, button")).toHaveCount(0);
  await expect(before).toContainText("12 new rows, usually 2,000. No longer open");
  // The alert's own event is no row: the alert has one.
  await expect(row(page, "Late orders")).toHaveCount(1);
  await page.getByLabel("Only problems").check();
  await expect(row(page, "usually 2,000")).toHaveCount(0);
  await expect(row(page, "Went from")).toHaveCount(1);
  await row(page, "Went from").getByRole("link", { name: "parcels" }).click();
  await expect(page).toHaveURL("/w/acme/catalog/main/sales/parcels");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("parcels");
});

test("a page of alerts' events holds no row back that was read, and Show more goes on behind it", async ({ page }) => {
  const [table, alert] = [EVENTS.find((e) => e.id === 4), EVENTS.find((e) => e.subject_kind === "alert")];
  const fired = (id: number, fired_at: string) => ({ ...alert, id, fired_at });
  const second = {
    items: [fired(7, "2026-11-25T09:00:00Z"), fired(6, "2026-11-24T09:00:00Z")],
    next_page_token: "third",
  };
  const first = { items: [table, fired(8, "2026-11-26T09:00:00Z")], next_page_token: "second" };
  const since = (id: string, title: string, state_since: string) => ({
    ...ALERTS[0],
    id,
    document: { ...ALERTS[0]?.document, title },
    state_since,
  });
  await wide(page);
  await open(page, "/w/acme/alerts", {
    ...alertPages(),
    ...may("alerts", "catalog"),
    [`GET ${WS}/alerts`]: {
      json: {
        items: [
          since("alr_7", "Between the two events", "2026-11-27T09:00:00Z"),
          since("alr_8", "On the second page", "2026-11-25T08:00:00Z"),
          since("alr_9", "Older than both pages", "2026-11-20T09:00:00Z"),
        ],
      },
    },
    [`GET ${WS}/alert-events`]: {
      json: (asked: URLSearchParams) =>
        ({ second, third: { items: [fired(5, "2026-11-19T09:00:00Z")] } })[asked.get("page_token") ?? ""] ?? first,
    },
  });
  await expect(row(page, "Went from")).toBeVisible();
  await expect(row(page, "Between the two events")).toBeVisible();
  await expect(row(page, "On the second page")).toHaveCount(0);
  const more = page.getByRole("button", { name: "Show more" });
  await more.click();
  await expect(row(page, "On the second page")).toBeVisible();
  await expect(row(page, "Older than both pages")).toHaveCount(0);
  await more.click();
  await expect(row(page, "Older than both pages")).toBeVisible();
  await expect(more).toHaveCount(0);
});

test("a table that gets another name or goes while the page is open shows so", async ({ page }) => {
  const table = `GET ${WS}/objects/tbl_parcels`;
  const overrides: Overrides = { ...alertPages(), ...may("alerts", "catalog") };
  const renamed = { ...OBJECT_ORDER, id: "tbl_parcels", name: "packages", full_name: "main.sales.packages" };
  await page.clock.install({ time: new Date(NOW) });
  const stubs = await stubApi(page, overrides);
  await page.goto("/w/acme/alerts");
  await stubs.settled();
  const drop = row(page, "Went from");
  await expect(drop.getByRole("link", { name: "parcels" })).toBeVisible();

  overrides[table] = { json: renamed };
  await page.clock.runFor(31_000);
  await expect(drop.getByRole("link", { name: "packages" })).toHaveAttribute(
    "href",
    /\/catalog\/main\/sales\/packages$/,
  );

  overrides[table] = { status: 404, json: { error: { code: "not_found", message: "No such object." } } };
  await page.clock.runFor(31_000);
  await expect(drop.getByRole("link")).toHaveCount(0);
  await expect(drop).toContainText("A table");
});

test("an alert and a finding that come or go while the page is open show without a reload", async ({ page }) => {
  const overrides: Overrides = { ...alertPages(), ...may("alerts", "catalog") };
  const [alerts, events] = [`GET ${WS}/alerts`, `GET ${WS}/alert-events`];
  overrides[alerts] = { json: { items: [] } };
  overrides[events] = { json: { items: EVENTS.filter((e) => e.id === 4) } };
  await page.clock.install({ time: new Date(NOW) });
  const stubs = await stubApi(page, overrides);
  await page.goto("/w/acme/alerts");
  await stubs.settled();
  await expect(row(page, "Went from")).toHaveCount(1);
  await expect(row(page, "No longer open")).toHaveCount(0);

  overrides[alerts] = { json: { items: ALERTS } };
  overrides[events] = {
    json: { items: EVENTS.filter((e) => e.id >= 4).map((e) => (e.id === 4 ? { ...e, resolved_at: NOW } : e)) },
  };
  await page.clock.runFor(31_000);
  await expect(row(page, "Late orders")).toBeVisible();
  await expect(row(page, "No new data, usually every 1 hour")).toBeVisible();
  await expect(row(page, "Went from")).toContainText("No longer open");
});

test("Only mine leaves out what was found on tables, and a failed read keeps the alerts", async ({ page }) => {
  await open(page, "/w/acme/alerts?owner=me", { ...alertPages(), ...may("alerts") });
  await expect(row(page, "Late orders")).toBeVisible();
  await expect(row(page, "No new data")).toHaveCount(0);

  const events = `GET ${WS}/alert-events`;
  const broken = { status: 500, json: { error: { code: "internal", message: "It broke." } } };
  await open(page, "/w/acme/alerts", { ...alertPages(), ...may("alerts"), [events]: broken });
  await expect(page.getByRole("heading", { name: "What was found on the tables could not be read" })).toBeVisible();
  await expect(row(page, "Late orders")).toBeVisible();
});

test("Find and Only problems keep the rows that fit, and Show all brings the rest back", async ({ page }) => {
  await wide(page);
  await open(page, "/w/acme/queries");
  await expect(row(page, "Which devices reported late yesterday?")).toBeVisible();
  await page.getByLabel("Only problems").check();
  await expect(row(page, "device_stats")).toBeVisible();
  await expect(row(page, "Which devices reported late yesterday?")).toHaveCount(0);
  await page.getByLabel("Only problems").uncheck();
  const find = page.getByRole("searchbox", { name: "Find a person, table or job" });
  await find.fill("LATE yesterday");
  await expect(page.locator("li.k-item")).toHaveCount(1);
  await find.fill("nothing has this");
  await expect(page.getByRole("heading", { name: "Nothing found" })).toBeVisible();
  await page.getByRole("button", { name: "Show all" }).click();
  await expect(find).toHaveValue("");
  await expect(row(page, "device_stats")).toBeVisible();
});

test("a row opens beside the list, by the keyboard too, and Close gives the focus back", async ({ page }) => {
  await wide(page);
  await open(page, "/w/acme/queries");
  const name = row(page, "Which devices reported late yesterday?").getByRole("button");
  await name.focus();
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/open=query/);
  const side = page.getByRole("complementary", { name: "Query" });
  await expect(side).toContainText("Which devices reported late yesterday?");
  await expect(name).toHaveAttribute("aria-current", "true");
  await fitsEverywhere(page, page.locator(".k-page"), { from: 1440 });
  await wide(page);
  await side.getByRole("button", { name: "Close" }).click();
  await expect(side).toHaveCount(0);
  await expect(page).toHaveURL("/w/acme/queries");
  await expect(name).toBeFocused();
});

test("two queries with the engine's same id open each its own", async ({ page }) => {
  await wide(page);
  const twin = (compute_id: string, statement_text: string) =>
    queryRow({
      query_id: "q_1",
      state: "finished",
      compute_id,
      statement_text,
      submitted_at: "2026-11-28T17:30:00Z",
      ended_at: "2026-11-28T17:30:01Z",
    });
  const [first, second] = [twin("cmp-1", "SELECT 'first'"), twin("cmp-2", "SELECT 'second'")];
  await open(page, "/w/acme/queries", { [`GET ${WS}/queries`]: { json: { items: [first, second] } } });
  // As the server does: the compute and the session name one of them, the id alone the first.
  const asked: string[] = [];
  await page.route(
    (url) => url.pathname === `${WS}/queries/q_1`,
    (route) => {
      const search = new URL(route.request().url()).searchParams;
      asked.push(`${search.get("compute")} ${search.get("session")}`);
      return route.fulfill({ json: search.get("compute") === second.compute_id ? second : first });
    },
  );
  const side = page.getByRole("complementary", { name: "Query" });
  await row(page, "'second'").getByRole("button").click();
  await expect(side).toContainText("SELECT 'second'");
  await row(page, "'first'").getByRole("button").click();
  await expect(side).toContainText("SELECT 'first'");
  // The address leads to the same query again.
  await page.reload();
  await expect(side).toContainText("SELECT 'first'");
  // So does its own page, for the one the id alone does not find.
  await row(page, "'second'").getByRole("button").click();
  await expect(side).toContainText("SELECT 'second'");
  await side.getByRole("link", { name: "All details" }).click();
  await expect(page).toHaveURL(/\/queries\/q_1\?compute=cmp-2&session=/);
  await expect(page.getByRole("main")).toContainText("SELECT 'second'");
  await expect(page.getByRole("main")).not.toContainText("SELECT 'first'");
  expect(new Set(asked)).toEqual(new Set([`cmp-1 ${first.session_id}`, `cmp-2 ${second.session_id}`]));
});

for (const answer of ["another", "gone"] as const) {
  test(`an address with the id alone opens the query that is shown, though a newer one has that id (${answer})`, async ({
    page,
  }) => {
    await wide(page);
    const twin = (compute_id: string, statement_text: string) =>
      queryRow({
        query_id: "q_1",
        state: "finished",
        compute_id,
        statement_text,
        submitted_at: "2026-11-28T17:30:00Z",
        ended_at: "2026-11-28T17:30:01Z",
      });
    const [shown, newer] = [twin("cmp-1", "SELECT 'shown'"), twin("cmp-2", "SELECT 'newer'")];
    await open(page, "/w/acme/queries", may("queries", "sql"));
    const asked: string[] = [];
    await page.route(
      (url) => url.pathname === `${WS}/queries/q_1`,
      (route) => {
        const compute = new URL(route.request().url()).searchParams.get("compute");
        asked.push(compute ?? "none");
        // The id alone finds the newest. "gone": even the whole key gets another query's record.
        const first = asked.length === 1 || (compute === "cmp-1" && answer === "another");
        return route.fulfill({ json: first ? shown : newer });
      },
    );
    await page.goto("/w/acme/queries?open=query:q_1");
    const side = page.getByRole("complementary", { name: "Query" });
    await expect(side).toContainText("SELECT 'shown'");
    await side.getByRole("button", { name: "Open in SQL" }).click();
    if (answer === "another") {
      await expect(page).toHaveURL(/\/w\/acme\/sql/);
      await expect(page.getByRole("textbox", { name: /SQL/ })).toContainText("SELECT 'shown'");
    } else {
      await expect(side).toContainText("It is not here any more");
      await expect(page).toHaveURL(/\/w\/acme\/queries/);
    }
    expect(asked).toEqual(["none", "cmp-1"]);
  });
}

for (const place of ["the details", "its own page"]) {
  test(`a link with the engine's id only is read anew on the next visit: ${place}`, async ({ page }) => {
    const twin = (compute_id: string, statement_text: string) =>
      queryRow({ query_id: "q_1", state: "finished", compute_id, statement_text });
    await wide(page);
    await open(page, "/w/acme/queries", may("queries", "sql"));
    const asked: string[] = [];
    await page.route(
      (url) => url.pathname === `${WS}/queries/q_1`,
      (route) => {
        asked.push(new URL(route.request().url()).searchParams.get("compute") ?? "none");
        // Since the first visit another session's query got the id.
        return route.fulfill({
          json: asked.length === 1 ? twin("cmp-1", "SELECT 'old'") : twin("cmp-2", "SELECT 'new'"),
        });
      },
    );
    const link = place === "the details" ? "/w/acme/queries?open=query:q_1" : "/w/acme/queries/q_1";
    await page.goto(link);
    const main = page.locator("body");
    await expect(main).toContainText("SELECT 'old'");
    await followLink(page, "/w/acme/computes");
    await expect(main).not.toContainText("SELECT 'old'");
    await followLink(page, link);
    await expect(main).toContainText("SELECT 'new'");
    await expect(main).not.toContainText("SELECT 'old'");
    expect(asked).toEqual(["none", "none"]);
  });
}

for (const place of ["the details", "its own page"]) {
  test(`an earlier visit's read that is still on its way says nothing on the next one: ${place}`, async ({ page }) => {
    const twin = (compute_id: string, statement_text: string) =>
      queryRow({ query_id: "q_1", state: "finished", compute_id, statement_text });
    await wide(page);
    await open(page, "/w/acme/queries", may("queries", "sql"));
    let late = () => {};
    const held = new Promise<void>((r) => (late = r));
    let asked = 0;
    await page.route(
      (url) => url.pathname === `${WS}/queries/q_1`,
      async (route) => {
        if (++asked > 1) return route.fulfill({ json: twin("cmp-2", "SELECT 'new'") });
        await held;
        // Left meanwhile: the read may have been given up.
        return route.fulfill({ json: twin("cmp-1", "SELECT 'old'") }).catch(() => undefined);
      },
    );
    const link = place === "the details" ? "/w/acme/queries?open=query:q_1" : "/w/acme/queries/q_1";
    const first = page.waitForRequest((r) => new URL(r.url()).pathname === `${WS}/queries/q_1`);
    await followLink(page, link);
    const read = await first;
    await followLink(page, "/w/acme/computes");
    await followLink(page, link);
    const main = page.locator("body");
    await expect(main).toContainText("SELECT 'new'");
    late();
    // Its answer has reached the page, or the read was given up; then the page has had time to show it.
    await (await read.response())?.finished();
    await nextPoll(page);
    await expect(main).toContainText("SELECT 'new'");
    await expect(main).not.toContainText("SELECT 'old'");
  });
}

test("an alert that may no longer be read shows nothing of what was read before", async ({ page }) => {
  await wide(page);
  await runningClock(page);
  const pages = { ...alertPages(), ...may("alerts", "sql") };
  const stubs = await stubApi(page, pages);
  await page.goto("/w/acme/alerts");
  await stubs.settled();
  await row(page, "Late orders").getByRole("button").click();
  const side = page.getByRole("complementary", { name: "Alert" });
  await expect(side.getByRole("button", { name: "See the rows" })).toBeVisible();
  pages[`GET ${WS}/alerts/${LATE}`] = {
    status: 404,
    json: { error: { code: "not_found", message: "No such alert." } },
  };
  // An alert is read again each minute.
  await nextPoll(page);
  await nextPoll(page);
  await expect(side).toContainText("It is not here any more");
  await expect(side.getByRole("button", { name: "See the rows" })).toHaveCount(0);
  await expect(side).not.toContainText("Late orders");
  // A later read that fails in another way says nothing of who may see it.
  pages[`GET ${WS}/alerts/${LATE}`] = { status: 500, json: { error: { code: "internal", message: "It broke." } } };
  await comeBack(page);
  await expect(side.getByRole("button", { name: "Try again" })).toBeVisible();
  await expect(side.getByRole("button", { name: "See the rows" })).toHaveCount(0);
  await expect(side).not.toContainText("Late orders");
});

test("a query's text that the server refused stays away when a later read fails", async ({ page }) => {
  await wide(page);
  await runningClock(page);
  const one = queryRow({ query_id: "q_1", state: "finished", statement_text: "SELECT 'secret'" });
  const pages: Overrides = {
    [`GET ${WS}/queries`]: { json: { items: [one] } },
    [`GET ${WS}/queries/q_1`]: { json: one },
  };
  const stubs = await stubApi(page, pages);
  await page.goto("/w/acme/queries");
  await stubs.settled();
  await row(page, "'secret'").getByRole("button").click();
  const side = page.getByRole("complementary", { name: "Query" });
  await expect(side).toContainText("SELECT 'secret'");
  pages[`GET ${WS}/queries/q_1`] = { status: 404, json: { error: { code: "not_found", message: "No such query." } } };
  await comeBack(page);
  await expect(side).toContainText("It is not here any more");
  pages[`GET ${WS}/queries/q_1`] = { status: 500, json: { error: { code: "internal", message: "It broke." } } };
  await comeBack(page);
  await expect(side.getByRole("button", { name: "Try again" })).toBeVisible();
  await expect(side).not.toContainText("secret");
});

test("a query's own page shows nothing of a text that was refused when it was to be opened", async ({ page }) => {
  await runningClock(page);
  const one = queryRow({ query_id: "q_1", state: "finished", statement_text: "SELECT 'secret'" });
  const pages: Overrides = { ...may("queries", "sql"), [`GET ${WS}/queries/q_1`]: { json: one } };
  const stubs = await stubApi(page, pages);
  await page.goto("/w/acme/queries/q_1");
  await stubs.settled();
  const main = page.getByRole("main");
  await expect(main).toContainText("SELECT 'secret'");
  pages[`GET ${WS}/queries/q_1`] = { status: 404, json: { error: { code: "not_found", message: "No such query." } } };
  await main.getByRole("button", { name: "Open in the SQL editor" }).click();
  await expect(main).toContainText("No such query");
  // A later read that fails in another way says nothing of who may see it.
  pages[`GET ${WS}/queries/q_1`] = { status: 500, json: { error: { code: "internal", message: "It broke." } } };
  await comeBack(page);
  await expect(main.getByRole("button", { name: "Try again" })).toBeVisible({ timeout: 10_000 });
  await expect(main).not.toContainText("secret");
});

test("a query's own page opens the text it shows, also when a newer query has the engine's id", async ({ page }) => {
  const twin = (compute_id: string, statement_text: string) =>
    queryRow({ query_id: "q_1", state: "finished", compute_id, statement_text });
  const [shown, newer] = [twin("cmp-1", "SELECT 'shown'"), twin("cmp-2", "SELECT 'newer'")];
  await open(page, "/w/acme/queries", may("queries", "sql"));
  const asked: string[] = [];
  await page.route(
    (url) => url.pathname === `${WS}/queries/q_1`,
    (route) => {
      const compute = new URL(route.request().url()).searchParams.get("compute");
      asked.push(compute ?? "none");
      // The id alone finds the newest.
      return route.fulfill({ json: asked.length === 1 || compute === "cmp-1" ? shown : newer });
    },
  );
  await page.goto("/w/acme/queries/q_1");
  const main = page.getByRole("main");
  await expect(main).toContainText("SELECT 'shown'");
  await main.getByRole("button", { name: "Open in the SQL editor" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql/);
  await expect(page.getByRole("textbox", { name: /SQL/ })).toContainText("SELECT 'shown'");
  expect(asked).toEqual(["none", "cmp-1"]);
});

test("a query that may no longer be read shows no text, though the list beside still has it", async ({ page }) => {
  await wide(page);
  const lost = queryRow({ query_id: "q_1", state: "finished", statement_text: "SELECT 'secret'" });
  await open(page, "/w/acme/queries", {
    [`GET ${WS}/queries`]: { json: { items: [lost] } },
    [`GET ${WS}/queries/q_1`]: { status: 404, json: { error: { code: "not_found", message: "No such query." } } },
  });
  await row(page, "'secret'").getByRole("button").click();
  const side = page.getByRole("complementary", { name: "Query" });
  await expect(side).toContainText("It is not here any more");
  await expect(side.getByRole("link", { name: "All details" })).toHaveCount(0);
  await expect(side).not.toContainText("secret");
});

test("a statement that is not the SQL page's own has no Stop, which the server would refuse", async ({ page }) => {
  await wide(page);
  const at = { submitted_at: "2026-11-28T17:40:40Z", state: "running" as const, source: "other" };
  const load = queryRow({ ...at, query_id: "q_l", statement_text: "COPY INTO t", statement_id: "stmt_l" });
  await open(page, "/w/acme/queries", {
    [`GET ${WS}/queries`]: { json: { items: [load] } },
    [`GET ${WS}/queries/q_l`]: { json: load },
  });
  await row(page, "COPY INTO t").getByRole("button").click();
  const side = page.getByRole("complementary", { name: "Query" });
  await expect(side.getByRole("link", { name: "All details" })).toBeVisible();
  await expect(side.getByRole("button", { name: "Stop" })).toHaveCount(0);
});

test("an alert whose query changed since offers no rows: the name may be another query's now", async ({ page }) => {
  await wide(page);
  await open(page, "/w/acme/alerts", { ...alertPages({ query_changed: true }), ...may("alerts", "sql") });
  await row(page, "Late orders").getByRole("button").click();
  const side = page.getByRole("complementary", { name: "Alert" });
  await expect(side).toContainText("Tell me when");
  await expect(side.getByRole("button", { name: "See the rows" })).toHaveCount(0);
});

test("an alert whose query changed after it was opened opens no text", async ({ page }) => {
  await wide(page);
  const answers: Overrides = { ...alertPages(), ...may("alerts", "sql") };
  const stubs = await open(page, "/w/acme/alerts", answers);
  await row(page, "Late orders").getByRole("button").click();
  const side = page.getByRole("complementary", { name: "Alert" });
  const rows = side.getByRole("button", { name: "See the rows" });
  await expect(rows).toBeVisible();
  // The query got another name, and a second one has the old name now.
  Object.assign(answers, alertPages({ query_changed: true }));
  await rows.click();
  await expect(side.getByRole("alert")).toContainText("The alert or its query was changed a moment ago.");
  await expect(rows).toHaveCount(0);
  await expect(page).toHaveURL(/\/w\/acme\/alerts/);
  expect(stubs.sent.filter((s) => s.path.includes("/versions/"))).toEqual([]);
});

test("See the rows does not take a read of the alert that began before its query was looked up", async ({ page }) => {
  await wide(page);
  await runningClock(page);
  const answers: Overrides = { ...alertPages(), ...may("alerts", "sql") };
  const stubs = await stubApi(page, answers);
  await page.goto("/w/acme/alerts");
  await stubs.settled();
  await row(page, "Late orders").getByRole("button").click();
  const side = page.getByRole("complementary", { name: "Alert" });
  const rows = side.getByRole("button", { name: "See the rows" });
  await expect(rows).toBeVisible();
  // The next read of the alert hangs; the ones after it say that its query changed.
  let reads = 0;
  await page.route(
    (url) => url.pathname === `${WS}/alerts/${LATE}`,
    (route) => (++reads === 1 ? undefined : route.fallback()),
  );
  await nextPoll(page);
  await nextPoll(page);
  await expect.poll(() => reads).toBe(1);
  Object.assign(answers, alertPages({ query_changed: true }));
  await rows.click();
  await expect(side.getByRole("alert")).toContainText("The alert or its query was changed a moment ago.");
  await expect(page).toHaveURL(/\/w\/acme\/alerts/);
  expect(reads).toBe(2);
  expect(stubs.sent.filter((s) => s.path.includes("/versions/"))).toEqual([]);
});

test("only a statement of the person's own can be stopped, and what a compute reported says so", async ({ page }) => {
  await wide(page);
  const at = { submitted_at: "2026-11-28T17:40:40Z", state: "running" as const };
  const mine = queryRow({ ...at, query_id: "q_a", statement_text: "SELECT 'mine'", statement_id: "stmt_a" });
  const other = queryRow({
    ...at,
    query_id: "q_b",
    statement_text: "SELECT 'other'",
    statement_id: "stmt_b",
    principal_id: "usr_priya",
    principal_name: "Priya Shah",
    reported_by: "compute",
  });
  await open(page, "/w/acme/queries", {
    [`GET ${WS}/queries`]: { json: { items: [mine, other] } },
    [`GET ${WS}/queries/q_a`]: { json: mine },
    [`GET ${WS}/queries/q_b`]: { json: other },
  });
  const side = page.getByRole("complementary", { name: "Query" });
  await expect(row(page, "'other'")).toContainText("reported by the compute");
  await expect(row(page, "'mine'")).not.toContainText("reported by the compute");
  await row(page, "'other'").getByRole("button").click();
  await expect(side).toContainText("SELECT 'other'");
  await expect(side).toContainText("Reported by the compute");
  await expect(side.getByRole("button", { name: "Stop" })).toHaveCount(0);
  await row(page, "'mine'").getByRole("button").click();
  await expect(side).toContainText("SELECT 'mine'");
  await expect(side.getByRole("button", { name: "Stop" })).toBeVisible();
});

test("See the rows opens the text the alert runs, which is a version of a saved query named by it", async ({
  page,
}) => {
  await wide(page);
  const stubs = await open(page, "/w/acme/alerts", { ...alertPages(), ...may("alerts", "sql") });
  await row(page, "Late orders").getByRole("button").click();
  await page.getByRole("complementary", { name: "Alert" }).getByRole("button", { name: "See the rows" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql$/);
  // By its id: the alert's document has the name only.
  await expect.poll(() => stubs.sent.some((s) => s.path === `${WS}/saved-queries/${QUERY}/versions/2`)).toBe(true);
});

test("on a phone a row opens a page of its own, and Back is the list", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page, "/w/acme/queries");
  await expect(page.getByRole("searchbox", { name: "Find a person, table or job" })).toHaveCount(0);
  await row(page, "Which devices reported late yesterday?").getByRole("button").click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Query");
  await expect(page.locator("li.k-item")).toHaveCount(0);
  await expect(page.getByRole("link", { name: "Activity" }).first()).toBeVisible();
  await page.goBack();
  await expect(page).toHaveURL("/w/acme/queries");
  await expect(row(page, "Which devices reported late yesterday?")).toBeVisible();
});

test("one kind that cannot be read says so, and the others stay", async ({ page }) => {
  const overrides: Overrides = {
    ...alertPages(),
    ...may("queries", "alerts"),
    [`GET ${WS}/alerts`]: { status: 500, json: { error: { code: "internal", message: "down" } } },
  };
  await open(page, "/w/acme/activity", overrides);
  await expect(page.getByText("The alerts could not be read")).toBeVisible({ timeout: 15_000 });
  await expect(row(page, "Which devices reported late yesterday?")).toBeVisible();
  Object.assign(overrides, alertPages());
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(row(page, "Late orders")).toBeVisible();
  await expect(page.getByText("The alerts could not be read")).toHaveCount(0);
});

test("every job's runs: a row opens the run, and a link's filters can be taken off", async ({ page }) => {
  const stubs = await open(page, "/w/acme/runs?state=failed&trigger=manual", {
    [RUNS]: { json: JOB_RUNS },
    ...may("jobs"),
  });
  const last = () =>
    new URL(
      stubs.sent
        .filter((s) => s.path === `${WS}/runs`)
        .at(-1)
        ?.request.url() ?? "http://none",
    ).searchParams;
  await expect.poll(() => last().get("state")).toBe("failed");
  expect(last().get("trigger")).toBe("manual");
  await page.getByRole("button", { name: "Remove the filter: Manual" }).click();
  await expect(page).toHaveURL("/w/acme/runs?state=failed");
  await expect.poll(() => last().has("trigger")).toBe(false);
  await page.getByRole("button", { name: "Remove the filter: Failed" }).click();
  await expect(page).toHaveURL("/w/acme/runs");

  await expect(page.locator("li.k-item")).toHaveCount(2);
  await expect(page.locator("li.k-item").filter({ hasText: "Failed after" })).toHaveCount(1);
  await page.locator("li.k-item").filter({ hasText: "Failed after" }).getByRole("link").click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/[^/]+\/runs\/run_212$/);
});

test("runs: one queued long ago is under what runs now, and once it ended where it was queued", async ({ page }) => {
  const at = (day: number, hour: number) => `2026-11-${day}T${String(hour).padStart(2, "0")}:00:00Z`;
  const first = [28, 27].map((day, i) =>
    fullRun(300 + i, "succeeded", { job_name: `short_${day}`, queued_at: at(day, 9), started_at: at(day, 9) }),
  );
  const going = fullRun(200, "running", {
    job_name: "still_going",
    queued_at: at(20, 9),
    started_at: at(20, 9),
    ended_at: null,
  });
  // Queued before the last run of the first page, and ended after it.
  const late = fullRun(201, "failed", {
    job_name: "ended_late",
    queued_at: at(26, 9),
    started_at: at(26, 9),
    ended_at: at(28, 17),
  });
  const stubs = await open(page, "/w/acme/runs", {
    [RUNS]: {
      json: (params: URLSearchParams) => {
        const state = params.get("state");
        if (state) return { items: [going].filter((r) => r.state === state) };
        return params.get("page_token") ? { items: [late, going] } : { items: first, next_page_token: "older" };
      },
    },
  });
  await expect(region(page, "Running now").locator("li.k-item")).toHaveText(/still_going/);
  await expect(row(page, "short_27")).toBeVisible();
  await expect(row(page, "ended_late")).toHaveCount(0);
  await page.getByRole("button", { name: "Show more" }).click();
  // The newest first by when each was queued: nothing comes in above the rows that were there.
  await expect(page.locator("li.k-item")).toHaveText([/still_going/, /short_28/, /short_27/, /ended_late/]);
  await expect(row(page, "ended_late")).toContainText("Failed after 56 hours");
  await expect(page.getByRole("button", { name: "Show more" })).toHaveCount(0);
  const states = stubs.sent.map((s) => new URL(s.request.url()).searchParams.get("state")).filter(Boolean);
  expect(new Set(states)).toEqual(new Set(["queued", "waiting", "running", "cancelling"]));
});

test("runs: one queued after the pages were read stays in the list when it fails", async ({ page }) => {
  const old = [1, 2].map((i) => fullRun(300 + i, "succeeded", { job_name: `short_${i}` }));
  const at = { job_name: "just_queued", queued_at: "2026-11-28T17:40:00Z", started_at: "2026-11-28T17:40:00Z" };
  let fresh: ReturnType<typeof fullRun> | undefined;
  await open(page, "/w/acme/runs", {
    [RUNS]: {
      json: (params: URLSearchParams) => {
        const state = params.get("state");
        const items = [...(fresh ? [fresh] : []), ...old];
        return state ? { items: items.filter((r) => r.state === state) } : { items, next_page_token: "older" };
      },
    },
  });
  await expect(row(page, "short_1")).toBeVisible();
  fresh = fullRun(400, "running", { ...at, ended_at: null });
  await expect(region(page, "Running now").locator("li.k-item")).toHaveText(/just_queued/, { timeout: 15_000 });
  fresh = fullRun(400, "failed", { ...at, ended_at: "2026-11-28T17:40:30Z" });
  await expect(row(page, "just_queued")).toContainText("Failed after", { timeout: 15_000 });
});

test("runs: every run that goes on is listed, however many answers it takes", async ({ page }) => {
  const going = Array.from({ length: 7 }, (_, i) =>
    fullRun(500 + i, "running", { job_name: `going_${i}`, ended_at: null }),
  );
  await open(page, "/w/acme/runs", {
    [RUNS]: {
      json: (params: URLSearchParams) => {
        const state = params.get("state");
        if (!state) return { items: [fullRun(300, "succeeded")], next_page_token: "older" };
        if (state !== "running") return { items: [] };
        const i = Number(params.get("page_token") ?? 0);
        return { items: [going[i]], ...(i < 6 ? { next_page_token: String(i + 1) } : {}) };
      },
    },
  });
  await expect(region(page, "Running now").locator("li.k-item")).toHaveCount(7);
});

test("runs: one that ends while the last page is read takes nothing from the list", async ({ page }) => {
  const at = { job_name: "just_queued", queued_at: "2026-11-28T17:40:00Z", started_at: "2026-11-28T17:40:00Z" };
  const ending = { ...at, job_name: "ends_soon" };
  const first = fullRun(302, "succeeded", { job_name: "first_page" });
  const older = fullRun(301, "succeeded", { job_name: "last_page" });
  let going: ReturnType<typeof fullRun>[] = [];
  let done: ReturnType<typeof fullRun>[] = [];
  let asked = 0;
  await open(page, "/w/acme/runs", {
    [RUNS]: {
      json: (params: URLSearchParams) => {
        const state = params.get("state");
        if (state === "running") asked++;
        if (state) return { items: going.filter((r) => r.state === state) };
        if (params.get("page_token")) return { items: [older] };
        return { items: [...going, ...done, first], next_page_token: "older" };
      },
    },
  });
  await expect(row(page, "first_page")).toBeVisible();
  going = [fullRun(401, "running", { ...ending, ended_at: null }), fullRun(400, "running", { ...at, ended_at: null })];
  await expect(region(page, "Running now").locator("li.k-item")).toHaveCount(2, { timeout: 15_000 });

  // One ends while the next page is on its way: that page still comes.
  let release = () => {};
  const held = new Promise<void>((done) => (release = done));
  await page.route(/\/runs\?.*page_token=older/, async (route) => {
    await held;
    await route.fallback();
  });
  await page.getByRole("button", { name: "Show more" }).click();
  done = [fullRun(401, "failed", { ...ending, ended_at: "2026-11-28T17:40:30Z" })];
  going = going.slice(1);
  const before = asked;
  await expect.poll(() => asked, { timeout: 15_000 }).toBeGreaterThan(before + 1);
  release();
  await expect(row(page, "last_page")).toBeVisible();
  await expect(row(page, "ends_soon")).toContainText("Failed after", { timeout: 15_000 });

  // Every page is read now, and the one that goes on stays, also when it ends.
  await expect(page.getByRole("button", { name: "Show more" })).toHaveCount(0);
  await expect(region(page, "Running now").locator("li.k-item")).toHaveText(/just_queued/);
  done = [...done, fullRun(400, "failed", { ...at, ended_at: "2026-11-28T17:40:40Z" })];
  going = [];
  await expect(row(page, "just_queued")).toContainText("Failed after", { timeout: 15_000 });
});

test("runs: one queued after the last page was read shows, and stays when it ends", async ({ page }) => {
  const at = { job_name: "just_queued", queued_at: "2026-11-28T17:40:00Z", started_at: "2026-11-28T17:40:00Z" };
  let fresh: ReturnType<typeof fullRun> | undefined;
  await open(page, "/w/acme/runs", {
    [RUNS]: {
      json: (params: URLSearchParams) => {
        const state = params.get("state");
        const top = fresh ? [fresh] : [];
        if (state) return { items: top.filter((r) => r.state === state) };
        if (params.get("page_token")) return { items: [fullRun(301, "succeeded", { job_name: "last_page" })] };
        return { items: [...top, fullRun(302, "succeeded", { job_name: "first_page" })], next_page_token: "older" };
      },
    },
  });
  await page.getByRole("button", { name: "Show more" }).click();
  await expect(row(page, "last_page")).toBeVisible();
  fresh = fullRun(400, "running", { ...at, ended_at: null });
  await expect(region(page, "Running now").locator("li.k-item")).toHaveText(/just_queued/, { timeout: 15_000 });
  fresh = fullRun(400, "failed", { ...at, ended_at: "2026-11-28T17:40:30Z" });
  await expect(row(page, "just_queued")).toContainText("Failed after", { timeout: 15_000 });
});

test("runs: one that ends leaves the failure of Show more, and its retry, on the page", async ({ page }) => {
  const at = { job_name: "ends_soon", queued_at: "2026-11-28T17:40:00Z", started_at: "2026-11-28T17:40:00Z" };
  const first = fullRun(302, "succeeded", { job_name: "first_page" });
  let now = fullRun(400, "running", { ...at, ended_at: null });
  let asked = 0;
  let broken = true;
  const overrides: Overrides = {
    [RUNS]: {
      json: (params: URLSearchParams) => {
        const state = params.get("state");
        if (state === "running") asked++;
        if (state) return { items: [now].filter((r) => r.state === state) };
        if (params.get("page_token")) return { items: [fullRun(301, "succeeded", { job_name: "last_page" })] };
        return { items: [first], next_page_token: "older" };
      },
    },
  };
  await open(page, "/w/acme/runs", overrides);
  await expect(region(page, "Running now").locator("li.k-item")).toHaveText(/ends_soon/, { timeout: 15_000 });
  await page.route(/\/runs\?.*page_token=older/, (route) =>
    broken ? route.fulfill({ status: 500, json: { error: { code: "internal", message: "down" } } }) : route.fallback(),
  );
  await page.getByRole("button", { name: "Show more" }).click();
  const failed = page.getByText("The runs could not be read");
  await expect(failed).toBeVisible({ timeout: 15_000 });
  now = fullRun(400, "failed", { ...at, ended_at: "2026-11-28T17:40:30Z" });
  const before = asked;
  await expect.poll(() => asked, { timeout: 15_000 }).toBeGreaterThan(before + 1);
  await expect(failed).toBeVisible();
  broken = false;
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(row(page, "last_page")).toBeVisible();
  await expect(failed).toHaveCount(0);
});

test("a kind whose next page fails keeps no row of the others back", async ({ page }) => {
  const answer = ACCESS_REQUESTS_PAGE[`GET ${WS}/access-requests`] as { json: { items: object[] } };
  const [waiting] = answer.json.items;
  const overrides: Overrides = {
    [`GET ${WS}/access-requests`]: {
      json: { items: [{ ...waiting, created_at: "2026-11-28T17:41:30Z" }], next_page_token: "older" },
    },
    ...may("queries"),
  };
  await open(page, "/w/acme/activity", overrides);
  await expect(page.getByRole("button", { name: "Show more" })).toBeVisible();
  await expect(row(page, "Which devices reported late yesterday?")).toHaveCount(0);
  overrides[`GET ${WS}/access-requests`] = {
    status: 500,
    json: { error: { code: "internal", message: "down" } },
  };
  await page.getByRole("button", { name: "Show more" }).click();
  await expect(page.getByText("The requests could not be read")).toBeVisible({ timeout: 15_000 });
  await expect(row(page, "Which devices reported late yesterday?")).toBeVisible();
  await expect(page.getByRole("button", { name: "Show more" })).toHaveCount(0);
});

test("runs: a state the server does not know is not asked for", async ({ page }) => {
  const stubs = await open(page, "/w/acme/runs?state=sleeping", { [RUNS]: { json: JOB_RUNS } });
  await expect(page.locator("li.k-item")).toHaveCount(2);
  await expect(page.getByRole("button", { name: /^Remove the filter/ })).toHaveCount(0);
  const asked = stubs.sent.filter((s) => s.path === `${WS}/runs`);
  expect(asked.length).toBeGreaterThan(0);
  expect(asked.every((s) => !new URL(s.request.url()).searchParams.has("state"))).toBe(true);
});

test("runs: none yet, no match, and a list that cannot be read", async ({ page }) => {
  const overrides: Overrides = { [RUNS]: { json: { items: [] } } };
  await open(page, "/w/acme/runs", overrides);
  await expect(page.getByRole("heading", { name: "No runs yet" })).toBeVisible();
  await page.goto("/w/acme/runs?state=failed");
  await expect(page.getByRole("heading", { name: "Nothing found" })).toBeVisible();
  await page.getByRole("button", { name: "Show all" }).click();
  await expect(page).toHaveURL("/w/acme/runs");
  await expect(page.getByRole("heading", { name: "No runs yet" })).toBeVisible();
  overrides[RUNS] = {
    status: 403,
    json: { error: { code: "forbidden", class: "PERMISSION_DENIED", message: "refused" } },
  };
  await page.goto("/w/acme/runs");
  await expect(page.getByRole("alert").first()).toBeVisible();
  await expect(page.getByRole("heading", { name: "No runs yet" })).toHaveCount(0);
});

test("the list fits every width, light and dark, and is clean for a screen reader", async ({ page }) => {
  const long = fullRun(213, "succeeded", {
    job_name: "recalculate_every_customer_balance_for_the_quarter".repeat(2),
  });
  await open(page, "/w/acme/runs", { [RUNS]: { json: { items: [long, ...JOB_RUNS.items] } }, ...may("jobs") });
  await expect(row(page, "recalculate_every_customer")).toBeVisible();
  await fitsEverywhere(page, page.locator(".k-page"));
});
