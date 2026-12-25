// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Request access: a refused open that names the item offers the form, and one that does not stays "not found"; what is
// sent; the list of requests, where an answer may give another level than the one asked for.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { ACCESS_REQUESTS_SERVED } from "../src/lib/requests/served";
import { ERROR } from "./auth-helpers";
import { ACCESS_REQUESTS_PAGE, FILES_PAGE, ME, NB_FILE, NOW, stubApi, type Overrides } from "./stubs";

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const LIST = "/w/acme/files/access-requests";
/** Until the server answers the request routes (ACC-S), no page offers the form and the list is not found. */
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
    what: "SQL file",
    path: "/w/acme/sql/churn.sql",
    name: "churn.sql",
    level: 2,
    overrides: { [`POST ${W}/tickets`]: offered("file/fil_churn", "churn.sql") },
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
    await expect(page.getByText("Owned by Meera Kapoor, in acme.")).toBeVisible();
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

const answers = (page: Page) => page.getByRole("region", { name: "To answer" }).locator("tbody tr");

servedTest("the list has what waits for an answer and what the person sent", async ({ page }) => {
  await open(page, LIST, ACCESS_REQUESTS_PAGE);
  await expect(answers(page)).toHaveCount(2);
  await expect(answers(page).first()).toContainText("I am on call this week");
  const sent = page.getByRole("region", { name: "Sent" }).locator("tbody tr");
  await expect(sent).toHaveCount(2);
  await expect(sent.nth(0)).toContainText("Waiting");
  await expect(sent.nth(1)).toContainText(/Approved\s*by Meera Kapoor/);
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
});

servedTest("an approval gives the chosen level, a decline gives nothing", async ({ page }) => {
  const { stubs, posts } = await open(page, LIST, {
    ...ACCESS_REQUESTS_PAGE,
    [`POST ${REQUESTS}/arq_1:approve`]: answered("arq_1", "approved"),
    [`POST ${REQUESTS}/arq_2:decline`]: answered("arq_2", "declined"),
  });
  const reads = () => stubs.sent.filter((s) => s.method === "GET" && s.path === REQUESTS).length;
  const level = page.getByRole("combobox", { name: "Access to give Ravi Shah on fleet-health" });
  await expect(level).toHaveValue("run");
  await level.selectOption("view");
  const before = reads();
  await page.getByRole("button", { name: "Approve the request of Ravi Shah for fleet-health" }).click();
  await expect(page.getByRole("status").filter({ hasText: "Ravi Shah now has" })).toContainText("fleet-health");
  await expect(page.getByRole("heading", { name: "To answer" })).toBeFocused();
  await expect.poll(reads).toBeGreaterThan(before);
  await page.getByRole("button", { name: "Decline the request of Ravi Shah for Sales overview" }).dblclick();
  await expect(page.getByText("The request of Ravi Shah for Sales overview was declined.")).toBeVisible();
  expect(posts()).toEqual([
    { path: "/access-requests/arq_1:approve", body: { verbs: ["READ"] } },
    { path: "/access-requests/arq_2:decline", body: null },
  ]);
});

servedTest("an answer the server refuses says whose request it was, and reads the list again", async ({ page }) => {
  const { stubs } = await open(page, LIST, {
    ...ACCESS_REQUESTS_PAGE,
    [`POST ${REQUESTS}/arq_1:approve`]: { status: 409, json: ERROR("KRISHIV_CONFLICT") },
  });
  const reads = () => stubs.sent.filter((s) => s.method === "GET" && s.path === REQUESTS).length;
  const before = reads();
  await page.getByRole("button", { name: "Approve the request of Ravi Shah for fleet-health" }).click();
  await expect(page.getByText("The request of Ravi Shah for fleet-health was not answered")).toBeVisible();
  await expect(page.locator("[tabindex='-1']:focus")).toContainText("was not answered");
  await expect.poll(reads).toBeGreaterThan(before);
});

servedTest("without requests both parts say so", async ({ page }) => {
  await open(page, LIST);
  await expect(page.getByText("No request waits for your answer")).toBeVisible();
  await expect(page.getByText("You have not asked for access")).toBeVisible();
});

servedTest("the answer's controls are in view at every width", async ({ page }) => {
  await open(page, LIST, ACCESS_REQUESTS_PAGE);
  const list = page.getByRole("region", { name: "To answer" });
  await expect(list).toBeVisible();
  for (const width of [360, 390, 767, 768, 1023, 1024, 1279, 1280, 1440]) {
    await page.setViewportSize({ width, height: 900 });
    await expect.poll(() => list.evaluate((e) => e.scrollWidth - e.clientWidth), { message: `${width} px` }).toBe(0);
  }
});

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

servedTest("verbs that are no level on offer are never answered with another one unasked", async ({ page }) => {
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
  await expect(answers(page).nth(0)).toContainText("READ, SOMETHING_NEW");
  const approve = page.getByRole("button", { name: "Approve the request of Ravi Shah for fleet-health" });
  await expect(approve).toBeDisabled();
  await page.getByRole("combobox", { name: "Access to give Ravi Shah on fleet-health" }).selectOption("view");
  await approve.click();
  await expect(page.getByRole("status").filter({ hasText: "Ravi Shah now has" })).toContainText("fleet-health");
  // A kind the console does not know has no levels: the row shows the verbs, and they are what is given.
  await expect(answers(page).nth(1).getByRole("combobox")).toHaveCount(0);
  await page.getByRole("button", { name: "Approve the request of Ravi Shah for novelty" }).click();
  await expect(page.getByRole("status").filter({ hasText: "novelty" })).toContainText("READ, RUN");
  expect(posts()).toEqual([
    { path: "/access-requests/arq_1:approve", body: { verbs: ["READ"] } },
    { path: "/access-requests/arq_2:approve", body: { verbs: ["READ", "RUN"] } },
  ]);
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
  await expect(page.getByText("None found so far. There may be more.")).toHaveCount(2);
  await expect(page.getByText("No request waits for your answer")).toHaveCount(0);
  await page.route(`**${REQUESTS}?page_token=p2`, (route) =>
    route.fulfill({ json: { items: [asked("arq_1", "notebook/nb_health", "fleet-health", ["READ"])] } }),
  );
  await page.getByRole("button", { name: "Show more" }).click();
  await expect(answers(page)).toHaveCount(1);
  await expect(page.getByText("You have not asked for access")).toBeVisible();
});

servedTest("a list the server cut short says so, and never that there is nothing", async ({ page }) => {
  await open(page, LIST, { [`GET ${REQUESTS}`]: { json: { items: [], truncated: true } } });
  await expect(page.getByText("Only the newest requests are shown.")).toBeVisible();
  await expect(page.getByText("None found so far. There may be more.")).toHaveCount(2);
  await expect(page.getByText("You have not asked for access")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Show more" })).toHaveCount(0);
});

servedTest("a list the server cut short still shows what it found", async ({ page }) => {
  const items = [asked("arq_1", "tag/tag_1", "pii", ["USE"])];
  await open(page, LIST, { [`GET ${REQUESTS}`]: { json: { items, truncated: true } } });
  await expect(answers(page)).toHaveCount(1);
  await expect(page.getByRole("combobox", { name: "Access to give Ravi Shah on pii" })).toHaveValue("use");
  await expect(page.getByRole("button", { name: "Approve the request of Ravi Shah for pii" })).toBeEnabled();
  await expect(page.getByText("Only the newest requests are shown.")).toBeVisible();
  await expect(page.getByText("None found so far. There may be more.")).toHaveCount(1);
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
});

servedTest("a state this console does not know is shown as the server wrote it", async ({ page }) => {
  const mine = { requester: { kind: "person", id: ME.id, name: ME.name }, state: "expired" };
  const items = [{ ...asked("arq_1", "table/tbl_1", "readings", ["READ"]), ...mine }];
  await open(page, LIST, { [`GET ${REQUESTS}`]: { json: { items } } });
  await expect(page.getByRole("region", { name: "Sent" }).locator("tbody tr")).toContainText("expired");
});

test("while the server has no requests nothing links to the list, and its address is not found", async ({ page }) => {
  test.skip(ACCESS_REQUESTS_SERVED, "the request routes are served");
  const { stubs } = await open(page, "/w/acme/files/shared-with-me");
  const places = page.getByRole("navigation").filter({ has: page.getByRole("link", { name: "Shared by me" }) });
  await expect(places).toBeVisible();
  await expect(places.getByRole("link", { name: "Access requests" })).toHaveCount(0);

  await page.goto(LIST);
  await expect(page.getByRole("heading", { name: "Not found", level: 1 })).toBeVisible();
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
