// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Request access: a refused open that names the item offers the form, and one that does not stays "not found"; what is
// sent; the list of requests, where an answer may give another level than the one asked for.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { ACCESS_REQUESTS_SERVED } from "../src/lib/requests/served";
import { ERROR } from "./auth-helpers";
import {
  ACCESS_REQUESTS_PAGE,
  CAPABILITIES,
  FILES_PAGE,
  ME,
  NB_FILE,
  nextPoll,
  NOW,
  runningClock,
  stubApi,
  type Overrides,
} from "./stubs";

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const LIST = "/w/acme/access?tab=requests";
/** The address the list had before it became a tab. */
const OLD_LIST = "/w/acme/files/access-requests";
/** Until the server answers the request routes (ACC-S), no page offers the form and there is no list. */
const servedTest = ACCESS_REQUESTS_SERVED ? test : test.skip;
const REQUESTS = `${W}/access-requests`;

const OWNER = { kind: "person", id: "usr_meera", name: "Meera Kapoor" };
const offered = (object: string, name: string) => ({
  status: 403,
  json: ERROR("KRISHIV_PERMISSION_DENIED", { access_request: { object, name, owner: OWNER } }),
});

async function open(page: Page, path: string, overrides: Overrides = {}) {
  const url = test.info().project.use.baseURL ?? "http://127.0.0.1:4173";
  await page.context().addCookies([{ name: "krishiv_session", value: "s1", url }]);
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  const posts = () =>
    stubs.sent
      .filter((s) => s.method === "POST" && s.path.startsWith(REQUESTS))
      .map((s) => ({ path: s.path.slice(W.length), body: s.request.postDataJSON() as unknown }));
  return { stubs, posts };
}
const DASHBOARD = "/w/acme/dashboards/dash_sales";
const refusedDashboard: Overrides = {
  [`GET ${W}/dashboards/dash_sales`]: offered("dashboard/dash_sales", "Sales overview"),
};
const title = (page: Page, name: string) => page.getByRole("heading", { name: `You need access to ${name}` });
const send = (page: Page) => page.getByRole("button", { name: "Request access" });
const message = (page: Page) => page.getByRole("textbox", { name: "Message (optional)" });

const PLACES: { what: string; path: string; name: string; level: 1 | 2; overrides: Overrides }[] = [
  { what: "dashboard", path: DASHBOARD, name: "Sales overview", level: 1, overrides: refusedDashboard },
  {
    what: "query",
    path: "/w/acme/queries/q_nope",
    name: "churn by region",
    level: 1,
    overrides: { [`GET ${W}/queries/q_nope`]: offered("saved_query/sqry_churn", "churn by region") },
  },
  {
    what: "notebook",
    path: `/w/acme/notebooks/${NB_FILE}`,
    name: "fleet-health",
    level: 1,
    overrides: { [`POST ${W}/notebook-tickets`]: offered("notebook/nb_health", "fleet-health") },
  },
  {
    what: "volume",
    path: "/w/acme/files/main/raw/landing",
    name: "landing",
    level: 2,
    overrides: { ...FILES_PAGE, [`GET ${W}/objects/vol_landing`]: offered("volume/vol_landing", "landing") },
  },
];
for (const { what, path, name, level, overrides } of PLACES)
  servedTest(`a ${what} the person may ask for offers the form, with its name and owner only`, async ({ page }) => {
    await open(page, path, overrides);
    await expect(page.getByRole("heading", { level, name: `You need access to ${name}` })).toBeVisible();
    await expect(page.getByText("Owned by Meera Kapoor, in this workspace.")).toBeVisible();
    await expect(page.getByRole("heading", { level: 1 })).toHaveCount(1);
    await expect(send(page)).toBeEnabled();
  });

test("a refusal without the offer stays not found, and names nothing", async ({ page }) => {
  await open(page, DASHBOARD, {
    [`GET ${W}/dashboards/dash_sales`]: { status: 404, json: ERROR("KRISHIV_NOT_FOUND") },
  });
  await expect(page.getByText("No such dashboard")).toBeVisible();
  await expect(send(page)).toHaveCount(0);
});

test("a refusal that says nothing of a request is an error, not a page that does not exist", async ({ page }) => {
  await open(page, DASHBOARD, {
    [`GET ${W}/dashboards/dash_sales`]: { status: 403, json: ERROR("KRISHIV_PERMISSION_DENIED") },
  });
  await expect(page.getByRole("alert").first()).toBeVisible();
  await expect(page.getByText("No such dashboard")).toHaveCount(0);
  await expect(send(page)).toHaveCount(0);
});

servedTest("the request carries the level and the message, and the answer takes the focus", async ({ page }) => {
  const { posts } = await open(page, `/w/acme/notebooks/${NB_FILE}`, {
    [`POST ${W}/notebook-tickets`]: offered("notebook/nb_health", "fleet-health"),
    [`POST ${REQUESTS}`]: { status: 200, json: asked("arq_9", "notebook/nb_health", "fleet-health", ["READ", "RUN"]) },
  });
  const level = page.getByRole("combobox", { name: "Ask for" });
  await expect(level.getByRole("option")).toHaveCount(3);
  await level.selectOption("run");
  await message(page).fill("On call this week 🙂");
  await expect(page.getByText("19 of 500 characters")).toBeVisible();
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
  await send(page).click();
  await expect(page.getByRole("heading", { name: "Access requested" })).toBeFocused();
  expect(posts()).toEqual([
    {
      path: "/access-requests",
      body: { object: "notebook/nb_health", verbs: ["READ", "RUN"], message: "On call this week 🙂" },
    },
  ]);
});

servedTest("the answer names the level that was sent, not one picked while it was on its way", async ({ page }) => {
  const { posts } = await open(page, `/w/acme/notebooks/${NB_FILE}`, {
    [`POST ${W}/notebook-tickets`]: offered("notebook/nb_health", "fleet-health"),
    [`POST ${REQUESTS}`]: { status: 200, json: asked("arq_9", "notebook/nb_health", "fleet-health", ["READ", "RUN"]) },
  });
  let release = () => {};
  const held = new Promise<void>((done) => (release = done));
  await page.route(`**${REQUESTS}`, async (route) => {
    await held;
    await route.fallback();
  });
  const level = page.getByRole("combobox", { name: "Ask for" });
  await level.selectOption("run");
  await send(page).click();
  await expect(page.getByRole("button", { name: "Requesting…" })).toBeDisabled();
  await level.selectOption("edit");
  release();
  await expect(page.getByRole("heading", { name: "Access requested" })).toBeFocused();
  await expect(page.getByText("You asked for “Can run” on fleet-health.")).toBeVisible();
  expect(posts()).toMatchObject([{ body: { verbs: ["READ", "RUN"] } }]);
});

servedTest("a message that is too long is not sent, and keeps its text", async ({ page }) => {
  const { posts } = await open(page, DASHBOARD, refusedDashboard);
  await message(page).fill("x".repeat(501));
  await send(page).click();
  await expect(page.getByText("Shorten the message to 500 characters.")).toBeVisible();
  await expect(message(page)).toBeFocused();
  await expect(message(page)).toHaveValue("x".repeat(501));
  expect(posts()).toEqual([]);
  await message(page).fill("x".repeat(500));
  await expect(page.getByText("Shorten the message")).toHaveCount(0);
});

servedTest("a request that fails says so and keeps the message for another try", async ({ page }) => {
  const { posts } = await open(page, DASHBOARD, {
    ...refusedDashboard,
    [`POST ${REQUESTS}`]: { status: 409, json: ERROR("KRISHIV_CONFLICT") },
  });
  await message(page).fill("please");
  await send(page).click();
  await expect(page.getByText("The request was not sent")).toBeVisible();
  await expect(title(page, "Sales overview")).toBeVisible();
  await expect(message(page)).toHaveValue("please");
  await expect(send(page)).toBeEnabled();
  expect(posts()).toHaveLength(1);
});

const row = (page: Page, text: string) => page.locator("li.k-item").filter({ hasText: text });
const ASKS_RUN = "Ravi Shah asks to run fleet-health";
/** A request opened beside the list. */
async function openRequest(page: Page, text: string) {
  await page.setViewportSize({ width: 1440, height: 900 });
  await row(page, text).getByRole("button").click();
  return page.getByRole("complementary", { name: "Request" });
}
const asked = (id: string, object: string, name: string, verbs: string[]) => ({
  id,
  object,
  name,
  verbs,
  requester: { kind: "person", id: "usr_ravi", name: "Ravi Shah" },
  message: "",
  state: "open",
  created_at: "2026-11-20T09:00:00Z",
  version: 1,
});

const answered = (id: string, state: "approved" | "declined") => ({
  json: { ...asked(id, "notebook/nb_health", "fleet-health", ["READ"]), state, version: 2 },
});

servedTest("what waits for the person comes first, and what they asked for says how it stands", async ({ page }) => {
  await open(page, LIST, ACCESS_REQUESTS_PAGE);
  const waits = page.getByRole("region", { name: "Waits for you" });
  await expect(waits.getByRole("listitem")).toHaveCount(2);
  await expect(waits).toContainText(ASKS_RUN);
  await expect(waits).toContainText("Ravi Shah asks to read Sales overview");
  await expect(row(page, "You asked to read churn by region")).toContainText("Waits for an answer");
  await expect(row(page, "Operations")).toContainText("Access given by Meera Kapoor");
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);

  // The person's own request has no answer to give.
  const side = await openRequest(page, "churn by region");
  await expect(side).toContainText("Waits for an answer");
  await expect(side.getByRole("button", { name: /Give access|Decline/ })).toHaveCount(0);
});

servedTest("Give access gives what was asked for, once, and the details keep the result", async ({ page }) => {
  const { posts } = await open(page, LIST, {
    ...ACCESS_REQUESTS_PAGE,
    [`POST ${REQUESTS}/arq_1:approve`]: answered("arq_1", "approved"),
    [`POST ${REQUESTS}/arq_2:decline`]: answered("arq_2", "declined"),
  });
  await page.route(`**${REQUESTS}`, async (route) => {
    // The list the server has after each answer: a request that is decided is not in the reviewer's any more.
    const items = (ACCESS_REQUESTS_PAGE[`GET ${REQUESTS}`] as { json: { items: { id: string }[] } }).json.items;
    const done = posts().map((p) => p.path);
    const open = items.filter((r) => !done.some((path) => path.startsWith(`/access-requests/${r.id}:`)));
    await route.fulfill({ json: { items: open } });
  });
  let side = await openRequest(page, ASKS_RUN);
  // With its kind: a table and a schema may have one name.
  await expect(side).toContainText(/Run fleet-health\s*notebook/i);
  await expect(side).toContainText("I am on call this week");
  await side.getByRole("button", { name: "Give access" }).dblclick();
  await expect(side.getByRole("status")).toContainText("Access given");
  await expect(side.getByRole("button", { name: /Give access|Decline/ })).toHaveCount(0);
  await expect(row(page, "fleet-health")).toHaveCount(0);
  await expect(side.getByRole("status")).toContainText("Access given");

  side = await openRequest(page, "Sales overview");
  await side.getByRole("button", { name: "Decline" }).click();
  await expect(side.getByRole("status")).toContainText("Declined");
  await expect(page.getByRole("region", { name: "Waits for you" })).toHaveCount(0);
  expect(posts()).toEqual([
    { path: "/access-requests/arq_1:approve", body: { verbs: ["READ", "RUN"] } },
    { path: "/access-requests/arq_2:decline", body: null },
  ]);
});

/** The list with a clock that runs, and what the page reads when the person comes back to it after a while, or `soon`:
 *  before what was read is old. */
async function watched(page: Page, pages: Overrides) {
  await runningClock(page);
  const stubs = await stubApi(page, pages);
  await page.goto(LIST);
  await stubs.settled();
  return async (soon = false) => {
    // Who is signed in is asked too. The next return must not find that read on its way: it would not ask again.
    const me = page.waitForResponse((r) => new URL(r.url()).pathname === "/api/v1/me");
    if (!soon) await nextPoll(page);
    await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange", { bubbles: true })));
    await me;
    await stubs.idle();
  };
}

servedTest("a request that left the list without an answer given here is not shown any more", async ({ page }) => {
  const pages: Overrides = { ...ACCESS_REQUESTS_PAGE };
  const back = await watched(page, pages);
  const side = await openRequest(page, ASKS_RUN);
  await expect(side).toContainText("I am on call this week");
  pages[`GET ${REQUESTS}`] = { json: { items: [] } };
  await back();
  await expect(side).toContainText("It is not here any more");
  await expect(side).not.toContainText("I am on call this week");
  await expect(side).not.toContainText("Ravi Shah");
  await expect(side.getByRole("button", { name: /Give access|Decline/ })).toHaveCount(0);
});

servedTest("a request answered here stays for the person who answered it, and for nobody else", async ({ page }) => {
  const pages: Overrides = {
    ...ACCESS_REQUESTS_PAGE,
    [`POST ${REQUESTS}/arq_1:approve`]: answered("arq_1", "approved"),
  };
  const back = await watched(page, pages);
  const side = await openRequest(page, ASKS_RUN);
  pages[`GET ${REQUESTS}`] = { json: { items: [] } };
  await side.getByRole("button", { name: "Give access" }).click();
  await expect(row(page, "fleet-health")).toHaveCount(0);
  await back();
  await expect(side.getByRole("status")).toContainText("Access given");
  // Another tab of the browser has signed in somebody else.
  pages["GET /api/v1/me"] = { json: { ...ME, id: "m-2", name: "Bea Lindqvist" } };
  await back();
  await expect(side).toContainText("It is not here any more");
  await expect(side).not.toContainText("fleet-health");
});

servedTest("somebody else who signed in a moment ago does not see the request answered here", async ({ page }) => {
  const pages: Overrides = {
    ...ACCESS_REQUESTS_PAGE,
    [`POST ${REQUESTS}/arq_1:approve`]: answered("arq_1", "approved"),
  };
  const back = await watched(page, pages);
  const side = await openRequest(page, ASKS_RUN);
  pages[`GET ${REQUESTS}`] = { json: { items: [] } };
  await side.getByRole("button", { name: "Give access" }).click();
  await expect(row(page, "fleet-health")).toHaveCount(0);
  await expect(side.getByRole("status")).toContainText("Access given");
  pages["GET /api/v1/me"] = { json: { ...ME, id: "m-2", name: "Bea Lindqvist" } };
  await back(true);
  await expect(side).toContainText("It is not here any more");
  await expect(side).not.toContainText("fleet-health");
});

servedTest("another level than the one asked for is in the menu", async ({ page }) => {
  const { posts } = await open(page, LIST, {
    ...ACCESS_REQUESTS_PAGE,
    [`POST ${REQUESTS}/arq_1:approve`]: answered("arq_1", "approved"),
  });
  const side = await openRequest(page, ASKS_RUN);
  await side.getByRole("button", { name: "More actions: Give other access" }).click();
  await page.getByRole("menuitem", { name: "Give “Can view” access" }).click();
  await expect.poll(posts).toEqual([{ path: "/access-requests/arq_1:approve", body: { verbs: ["READ"] } }]);
});

servedTest("an answer to a request that was decided already says why, and the list is read again", async ({ page }) => {
  await open(page, LIST, {
    ...ACCESS_REQUESTS_PAGE,
    [`POST ${REQUESTS}/arq_1:approve`]: {
      status: 409,
      json: { error: { ...ERROR("KRISHIV_CONFLICT").error, message: "The request has been decided already." } },
    },
  });
  const side = await openRequest(page, ASKS_RUN);
  await page.route(`**${REQUESTS}`, (route) => route.fulfill({ json: { items: [] } }));
  await side.getByRole("button", { name: "Give access" }).click();
  await expect(side.getByRole("alert")).toContainText("The answer was not sent");
  await expect(side.getByRole("alert")).toContainText("The request has been decided already.");
  await expect(side).toContainText("It is not here any more");
  await expect(side).not.toContainText("I am on call this week");
  await expect(row(page, "fleet-health")).toHaveCount(0);
  await expect(side.getByRole("button", { name: /Give access|Decline/ })).toHaveCount(0);
});

servedTest("a list that was not read to its end does not say that somebody else answered", async ({ page }) => {
  await open(page, LIST, {
    ...ACCESS_REQUESTS_PAGE,
    [`POST ${REQUESTS}/arq_1:approve`]: {
      status: 409,
      json: { error: { ...ERROR("KRISHIV_CONFLICT").error, message: "Ravi Shah is suspended." } },
    },
  });
  const side = await openRequest(page, ASKS_RUN);
  await page.route(`**${REQUESTS}`, (route) => route.fulfill({ json: { items: [], truncated: true } }));
  await side.getByRole("button", { name: "Give access" }).click();
  await expect(side.getByRole("alert")).toContainText("Ravi Shah is suspended.");
  await expect(row(page, "fleet-health")).toHaveCount(0);
  await expect(side).not.toContainText("Somebody else has answered it.");
  await expect(side.getByRole("button", { name: "Decline" })).toBeVisible();
});

servedTest("a refused answer is no longer offered once the whole list does not have the request", async ({ page }) => {
  const pages: Overrides = {
    ...ACCESS_REQUESTS_PAGE,
    [`POST ${REQUESTS}/arq_1:approve`]: { status: 409, json: ERROR("KRISHIV_CONFLICT") },
  };
  const back = await watched(page, pages);
  const side = await openRequest(page, ASKS_RUN);
  pages[`GET ${REQUESTS}`] = { json: { items: [], truncated: true } };
  await side.getByRole("button", { name: "Give access" }).click();
  await expect(side.getByRole("alert")).toContainText("The answer was not sent");
  await expect(side.getByRole("button", { name: "Decline" })).toBeVisible();
  pages[`GET ${REQUESTS}`] = { json: { items: [] } };
  await back();
  await expect(side.getByRole("button", { name: /Give access|Decline/ })).toHaveCount(0);
  // Somebody else answered it, or this person may not see it any more: nothing of it is shown, and neither is said.
  await expect(side).toContainText("It is not here any more");
  await expect(side).not.toContainText("I am on call this week");
  await expect(side).not.toContainText("Ravi Shah");
  await expect(side).not.toContainText("Somebody else");
  // A later read that does not reach the end of the list takes nothing of that back.
  const other = asked("arq_9", "notebook/nb_other", "pump-health", ["READ"]);
  pages[`GET ${REQUESTS}`] = { json: { items: [other], truncated: true } };
  await back();
  await expect(row(page, "pump-health")).toBeVisible();
  await expect(side.getByRole("button", { name: /Give access|Decline/ })).toHaveCount(0);
  await expect(side).toContainText("It is not here any more");
});

servedTest("a request that was refused, left the list and is there again can be answered", async ({ page }) => {
  const pages: Overrides = {
    ...ACCESS_REQUESTS_PAGE,
    [`POST ${REQUESTS}/arq_1:approve`]: { status: 409, json: ERROR("KRISHIV_CONFLICT") },
  };
  const back = await watched(page, pages);
  const side = await openRequest(page, ASKS_RUN);
  pages[`GET ${REQUESTS}`] = { json: { items: [], truncated: true } };
  await side.getByRole("button", { name: "Give access" }).click();
  await expect(side.getByRole("alert")).toContainText("The answer was not sent");
  // The right to answer it is taken away, and given back: the request is the same as before.
  pages[`GET ${REQUESTS}`] = { json: { items: [] } };
  await back();
  await expect(side.getByRole("button", { name: /Give access|Decline/ })).toHaveCount(0);
  // It is on the second page now.
  const all = (ACCESS_REQUESTS_PAGE[`GET ${REQUESTS}`] as { json: { items: { id: string }[] } }).json.items;
  await page.route(
    (url) => url.pathname === REQUESTS,
    (route) =>
      route.fulfill({
        json: new URL(route.request().url()).searchParams.has("page_token")
          ? { items: all.filter((r) => r.id === "arq_1") }
          : { items: all.filter((r) => r.id !== "arq_1"), next_page_token: "p2" },
      }),
  );
  await back();
  await expect(side).toContainText("I am on call this week");
  await expect(side.getByRole("button", { name: "Give access" })).toBeEnabled();
  await expect(side.getByRole("button", { name: "Decline" })).toBeEnabled();
  await expect(side).not.toContainText("Somebody else has answered it.");
});

servedTest("a request changed after an answer that was refused gives only what it asks for now", async ({ page }) => {
  const pages: Overrides = {
    ...ACCESS_REQUESTS_PAGE,
    [`POST ${REQUESTS}/arq_1:approve`]: { status: 409, json: ERROR("KRISHIV_CONFLICT") },
  };
  const back = await watched(page, pages);
  const side = await openRequest(page, ASKS_RUN);
  // What became of the request is not known: the list was not read to its end.
  pages[`GET ${REQUESTS}`] = { json: { items: [], truncated: true } };
  await side.getByRole("button", { name: "Give access" }).click();
  await expect(side.getByRole("alert")).toContainText("The answer was not sent");
  // The person who asked wants less now, under the same id.
  const now = { ...asked("arq_1", "notebook/nb_health", "fleet-health", ["READ"]), version: 2 };
  pages[`GET ${REQUESTS}`] = { json: { items: [now] } };
  await back();
  await expect(row(page, "Ravi Shah asks to read fleet-health")).toBeVisible();
  await expect(side).not.toContainText("Run fleet-health");
  const approve = page.waitForRequest((r) => r.method() === "POST" && r.url().endsWith("/arq_1:approve"));
  await side.getByRole("button", { name: "Give access" }).click();
  expect((await approve).postDataJSON()).toEqual({ verbs: ["READ"] });
});

servedTest("once a request was seen changed, the one answered before does not come back", async ({ page }) => {
  const pages: Overrides = {
    ...ACCESS_REQUESTS_PAGE,
    [`POST ${REQUESTS}/arq_1:approve`]: { status: 409, json: ERROR("KRISHIV_CONFLICT") },
  };
  const back = await watched(page, pages);
  const side = await openRequest(page, ASKS_RUN);
  pages[`GET ${REQUESTS}`] = { json: { items: [], truncated: true } };
  await side.getByRole("button", { name: "Give access" }).click();
  await expect(side.getByRole("alert")).toContainText("The answer was not sent");
  const now = { ...asked("arq_1", "notebook/nb_health", "fleet-health", ["READ"]), version: 2 };
  pages[`GET ${REQUESTS}`] = { json: { items: [now] } };
  await back();
  await expect(side).not.toContainText("Run fleet-health");
  // The next read does not reach it.
  pages[`GET ${REQUESTS}`] = { json: { items: [], truncated: true } };
  await back();
  await expect(row(page, "Ravi Shah asks to read fleet-health")).toHaveCount(0);
  await expect(side).not.toContainText("Run fleet-health");
  await expect(side.getByRole("button", { name: /Give access|Decline/ })).toHaveCount(0);
});

servedTest(
  "a refusal of a request that is still open keeps both answers, with what the server says",
  async ({ page }) => {
    const { posts } = await open(page, LIST, {
      ...ACCESS_REQUESTS_PAGE,
      [`POST ${REQUESTS}/arq_1:approve`]: {
        status: 409,
        json: {
          error: {
            ...ERROR("KRISHIV_CONFLICT").error,
            message: "Ravi Shah is suspended.",
            hint: "Decline the request, or approve it once they are back.",
          },
        },
      },
      [`POST ${REQUESTS}/arq_1:decline`]: answered("arq_1", "declined"),
    });
    const side = await openRequest(page, ASKS_RUN);
    await side.getByRole("button", { name: "Give access" }).click();
    await expect(side.getByRole("alert")).toContainText("Ravi Shah is suspended.");
    await expect(side.getByRole("alert")).toContainText("Decline the request, or approve it once they are back.");
    await expect(side).not.toContainText("Somebody else has answered it.");
    await side.getByRole("button", { name: "Decline" }).click();
    await expect(side.getByRole("status")).toContainText("Declined");
    expect(posts().map((p) => p.path)).toEqual(["/access-requests/arq_1:approve", "/access-requests/arq_1:decline"]);
  },
);

servedTest("an answer that fails says so and can be sent again", async ({ page }) => {
  const { posts } = await open(page, LIST, {
    ...ACCESS_REQUESTS_PAGE,
    [`POST ${REQUESTS}/arq_1:decline`]: { status: 500, json: ERROR("INTERNAL_ERROR") },
  });
  const side = await openRequest(page, ASKS_RUN);
  const no = side.getByRole("button", { name: "Decline" });
  await no.click();
  await expect(side.getByRole("alert")).toContainText("The answer was not sent");
  await expect(no).toBeEnabled();
  await no.click();
  await expect.poll(() => posts().length).toBe(2);
});

servedTest("a refusal goes with its request, once the list does not have it any more", async ({ page }) => {
  const pages: Overrides = {
    ...ACCESS_REQUESTS_PAGE,
    [`POST ${REQUESTS}/arq_1:approve`]: {
      status: 409,
      json: { error: { ...ERROR("KRISHIV_CONFLICT").error, message: "Ravi Shah is suspended." } },
    },
  };
  const back = await watched(page, pages);
  const side = await openRequest(page, ASKS_RUN);
  await side.getByRole("button", { name: "Give access" }).click();
  await expect(side.getByRole("alert")).toContainText("Ravi Shah is suspended.");
  await expect(side.getByRole("button", { name: "Decline" })).toBeEnabled();
  // This person may not answer for the notebook any more.
  pages[`GET ${REQUESTS}`] = { json: { items: [] } };
  await back();
  await expect(side).toContainText("It is not here any more");
  await expect(side.getByRole("alert")).toHaveCount(0);
  await expect(side).not.toContainText("Ravi Shah");
});

servedTest("rights that are no level are never given as another level unasked", async ({ page }) => {
  const { posts } = await open(page, LIST, {
    [`GET ${REQUESTS}`]: {
      json: {
        items: [
          asked("arq_1", "notebook/nb_health", "fleet-health", ["READ", "SOMETHING_NEW"]),
          asked("arq_2", "something_new/x_1", "novelty", ["READ", "RUN"]),
        ],
      },
    },
    [`POST ${REQUESTS}/arq_1:approve`]: answered("arq_1", "approved"),
    [`POST ${REQUESTS}/arq_2:approve`]: answered("arq_2", "approved"),
  });
  let side = await openRequest(page, "fleet-health");
  await expect(side).toContainText("READ, SOMETHING_NEW");
  await expect(side).toContainText("Choose the access to give in the “…” menu.");
  await expect(side.getByRole("button", { name: "Give access", exact: true })).toHaveCount(0);
  await side.getByRole("button", { name: "More actions: Give other access" }).click();
  await page.getByRole("menuitem", { name: "Give “Can view” access" }).click();
  await expect.poll(() => posts().length).toBe(1);
  // A kind the console does not know has no levels: the details name the rights, and they are what is given.
  side = await openRequest(page, "novelty");
  await expect(side).toContainText("READ, RUN");
  await side.getByRole("button", { name: "Give access" }).click();
  await expect.poll(posts).toEqual([
    { path: "/access-requests/arq_1:approve", body: { verbs: ["READ"] } },
    { path: "/access-requests/arq_2:approve", body: { verbs: ["READ", "RUN"] } },
  ]);
});

servedTest(
  "a person who does not manage the workspace answers here too, and nothing of Access is read",
  async ({ page }) => {
    const { stubs } = await open(page, LIST, {
      ...ACCESS_REQUESTS_PAGE,
      [`GET ${W}/me/capabilities`]: {
        json: { ...CAPABILITIES, pages: CAPABILITIES.pages.filter((e) => e !== "access") },
      },
    });
    await expect(row(page, ASKS_RUN)).toBeVisible();
    await expect(page.getByRole("link", { name: "Who can reach what" })).toHaveCount(0);
    expect(stubs.sent.filter((s) => /\/(members|roles|groups)$/.test(s.path))).toEqual([]);
  },
);

servedTest("the address the list had before leads to the tab", async ({ page }) => {
  await open(page, OLD_LIST, ACCESS_REQUESTS_PAGE);
  await expect(page).toHaveURL(/\/w\/acme\/access\?tab=requests$/);
  await expect(row(page, ASKS_RUN)).toBeVisible();
});

servedTest("without requests the page says so", async ({ page }) => {
  await open(page, LIST);
  await expect(page.getByRole("heading", { name: "No requests" })).toBeVisible();
});

servedTest("on a phone the answers are in the bar above the menu, in view and large enough", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page, LIST, ACCESS_REQUESTS_PAGE);
  await row(page, ASKS_RUN).getByRole("button").click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Request");
  for (const name of ["Decline", "Give access"]) {
    const button = page.getByRole("button", { name, exact: true });
    await expect(button).toBeInViewport();
    expect((await button.boundingBox())!.height, name).toBeGreaterThanOrEqual(44);
  }
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
});

servedTest("a double click asks once, and spaces around the message are not sent", async ({ page }) => {
  const { posts } = await open(page, DASHBOARD, {
    ...refusedDashboard,
    [`POST ${REQUESTS}`]: { status: 200, json: asked("arq_9", "notebook/nb_health", "fleet-health", ["READ", "RUN"]) },
  });
  await message(page).fill("  please \n");
  await send(page).dblclick();
  await expect(page.getByRole("heading", { name: "Access requested" })).toBeFocused();
  expect(posts()).toEqual([
    { path: "/access-requests", body: { object: "dashboard/dash_sales", verbs: ["READ"], message: "please" } },
  ]);
});

servedTest("an empty first page does not say there is nothing while there is more", async ({ page }) => {
  await open(page, LIST, { [`GET ${REQUESTS}`]: { json: { items: [], next_page_token: "p2" } } });
  await expect(page.getByText("Nothing read so far fits.")).toBeVisible();
  await expect(page.getByRole("heading", { name: "No requests" })).toHaveCount(0);
  await page.route(`**${REQUESTS}?page_token=p2`, (route) =>
    route.fulfill({ json: { items: [asked("arq_1", "notebook/nb_health", "fleet-health", ["READ"])] } }),
  );
  await page.getByRole("button", { name: "Show more" }).click();
  await expect(row(page, "fleet-health")).toHaveCount(1);
});

servedTest("a list the server cut short says so, with what it found", async ({ page }) => {
  const items = [asked("arq_1", "tag/tag_1", "pii", ["USE"])];
  await open(page, LIST, { [`GET ${REQUESTS}`]: { json: { items, truncated: true } } });
  await expect(row(page, "pii")).toHaveCount(1);
  await expect(page.getByText("There are more requests than can be shown.")).toBeVisible();
});

test("while the server has no requests nothing links to the list, and its address is not found", async ({ page }) => {
  test.skip(ACCESS_REQUESTS_SERVED, "the request routes are served");
  const { stubs } = await open(page, "/w/acme/files/shared-with-me");
  const places = page.getByRole("navigation").filter({ has: page.getByRole("link", { name: "Shared by me" }) });
  await expect(places).toBeVisible();
  await expect(places.getByRole("link", { name: "Access requests" })).toHaveCount(0);

  await page.goto(OLD_LIST);
  await expect(page.getByRole("heading", { name: "Not found", level: 1 })).toBeVisible();
  await page.goto(LIST);
  await expect(page.getByRole("link", { name: "People" })).toHaveAttribute("aria-current", "page");
  await expect(page.getByRole("link", { name: /^Access requests/ })).toHaveCount(0);
  expect(stubs.sent.filter((s) => s.path.includes("/access-requests"))).toEqual([]);
});

test("while the server has no requests a refusal that names the item offers no form", async ({ page }) => {
  test.skip(ACCESS_REQUESTS_SERVED, "the request routes are served");
  const { posts } = await open(page, DASHBOARD, refusedDashboard);
  await expect(page.getByRole("alert").first()).toBeVisible();
  await expect(title(page, "Sales overview")).toHaveCount(0);
  await expect(send(page)).toHaveCount(0);
  expect(posts()).toEqual([]);
});
