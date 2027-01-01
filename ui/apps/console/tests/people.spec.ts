// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// People: one row each with when they were last here and their role; whoever asks for access is answered here; Invite
// sends one request per address and shows each link once, with what did not work named. The rest is on a person's page.
import { expect, test, type Page } from "@playwright/test";
import { ALL_WORKSPACES, nextPoll, NOW, PEOPLE, runningClock, stubApi, ONE_WORKSPACE, type Overrides } from "./stubs";
import { asks, asksTable, REQUESTS } from "./people-stubs";
import { fitsEverywhere } from "./widths";

async function open(page: Page, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto("/org/people");
  await stubs.settled();
  return stubs;
}

const posts = (stubs: Awaited<ReturnType<typeof open>>, path: string) =>
  stubs.sent.filter((s) => s.method === "POST" && s.path === path);

const rows = (page: Page) => page.getByRole("list", { name: "People" }).getByRole("listitem");
const invite = (page: Page) => page.getByRole("dialog", { name: "Invite people" });
const openInvite = (page: Page) => page.getByRole("button", { name: "Invite", exact: true }).click();

test("a row says who, when they were last here or why not, and their role; it opens the person", async ({ page }) => {
  await open(page, ONE_WORKSPACE);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("People");
  await expect(rows(page)).toHaveText([
    /Asha Rao \(you\)\s*asha@example\.com, \s*signed in today at 8:10\sAM\s*Admin$/,
    /Lena Fischer\s*lena\.fischer@example\.com, \s*suspended\s*Operator$/,
    /Meera Kapoor\s*meera\.kapoor@example\.com, \s*invited\s*Viewer$/,
    /Priya Shah\s*priya\.shah@example\.com, \s*needs a new sign-in\s*Operator$/,
  ]);
  // Four people need no search.
  await expect(page.getByRole("searchbox")).toHaveCount(0);
  await fitsEverywhere(page, page.getByRole("main"));
  await rows(page).last().getByRole("link", { name: "Priya Shah" }).click();
  await expect(page).toHaveURL(`/org/people/${PEOPLE.items[3]?.id}`);
});

test("more than ten people can be searched", async ({ page }) => {
  const more = Array.from({ length: 8 }, (_, i) => ({ ...PEOPLE.items[1], id: `usr_${i}`, name: `Person ${i}` }));
  await open(page, { ...ONE_WORKSPACE, "GET /api/v1/org/people": { json: { items: [...PEOPLE.items, ...more] } } });
  const find = page.getByRole("searchbox", { name: "Find a person" });
  await find.fill("PRIYA");
  await expect(rows(page)).toHaveCount(1);
  await find.fill("nobody");
  await expect(page.getByText("Nobody matches")).toBeVisible();
});

test("today and yesterday move on past midnight while the list is open", async ({ page }) => {
  await page.clock.install({ time: new Date(NOW) });
  const stubs = await stubApi(page);
  await page.goto("/org/people");
  await stubs.settled();
  await expect(rows(page).first()).toContainText("signed in today at");
  // 17:41 UTC to 00:01 the next day: the minute tick reads the new day.
  await page.clock.fastForward("06:20:00");
  await expect(rows(page).first()).toContainText("signed in yesterday at");
});

test("a role changed elsewhere shows while the list is open", async ({ page }) => {
  const overrides: Overrides = { ...ONE_WORKSPACE };
  await runningClock(page);
  const stubs = await stubApi(page, overrides);
  await page.goto("/org/people");
  await stubs.settled();
  await expect(rows(page).nth(2)).toHaveText(/Viewer$/);
  overrides["GET /api/v1/org/people"] = {
    json: {
      ...PEOPLE,
      items: PEOPLE.items.map((p) =>
        p.name === "Meera Kapoor" ? { ...p, workspaces: p.workspaces.map((w) => ({ ...w, role: "admin" })) } : p,
      ),
    },
  };
  await nextPoll(page);
  await expect(rows(page).nth(2)).toHaveText(/Admin$/);
});

test("Invite sends one request per address and shows each invitation link once", async ({ page }) => {
  const stubs = await open(page);
  await openInvite(page);
  const box = invite(page).getByLabel("Email");
  await expect(box).toBeFocused();
  await fitsEverywhere(page, invite(page), { modal: true });
  // Nothing written: said so before anything is sent.
  await invite(page).getByRole("button", { name: "Make the invitation" }).click();
  await expect(page.getByText("Enter an email address.")).toBeVisible();
  expect(posts(stubs, "/api/v1/org/people")).toHaveLength(0);

  await box.fill("Ana Silva <ana@example.com>\nben@example.com\n\nCarla Diaz, carla@example.com");
  await invite(page).getByRole("button", { name: "Make 3 invitations" }).click();
  const ready = page.getByRole("dialog", { name: "3 invitations ready" });
  await expect(ready).toContainText("Each works once, until December 5.");
  const sent = posts(stubs, "/api/v1/org/people");
  expect(sent.map((s) => s.request.postDataJSON())).toEqual([
    { name: "Ana Silva", email: "ana@example.com" },
    { name: "ben", email: "ben@example.com" },
    { name: "Carla Diaz", email: "carla@example.com" },
  ]);
  for (const s of sent) {
    expect(s.request.headers()["x-krishiv-csrf"]).toBe("1");
    expect(s.request.headers()["idempotency-key"]).toMatch(/^[0-9a-f-]{36}$/);
  }
  // Each request is its own, so a repeat of one is never taken as another.
  expect(new Set(sent.map((s) => s.request.headers()["idempotency-key"])).size).toBe(3);
  await expect(ready.getByLabel("Invitation link for Ana Silva")).toHaveValue(
    "https://console.example.com/invite/inv-anaexamplecom",
  );
  await expect(ready.getByRole("button", { name: "Copy all links" })).toBeVisible();
  // The list is read again; Done takes the links off the page for good.
  await expect
    .poll(() => stubs.sent.filter((s) => s.method === "GET" && s.path === "/api/v1/org/people").length)
    .toBeGreaterThan(1);
  await ready.getByRole("button", { name: "Done" }).click();
  await expect(page.getByLabel("Invitation link for Ana Silva")).toHaveCount(0);
});

/** The workspace Asha (`ME`) and most others are in. */
const ACME = "ws_01jde6x3rgf8xsrbaebxn7q37a";
const joinStubs = (people: string[]): Overrides =>
  Object.fromEntries(
    people.flatMap((p) => [
      [`PUT /api/v1/w/${ACME}/role-bindings/usr_${p}`, { json: { roles: ["operator"] } }],
      [`POST /api/v1/w/${ACME}/members`, { status: 201, json: {} }],
    ]),
  );

test("Invite gives each person the chosen role in the workspace, after their 201", async ({ page }) => {
  const stubs = await open(page, joinStubs(["anaexamplecom", "benexamplecom"]));
  await openInvite(page);
  await invite(page).getByLabel("Email").fill("ana@example.com, ben@example.com");
  // The role is asked only once a workspace is chosen; Viewer first.
  await expect(invite(page).getByRole("radio")).toHaveCount(0);
  await invite(page).getByLabel("Workspace", { exact: true }).selectOption({ label: "acme" });
  await expect(invite(page).getByRole("radio", { name: /^Viewer/ })).toBeChecked();
  await invite(page)
    .getByRole("radio", { name: /^Operator/ })
    .check();
  await invite(page).getByRole("button", { name: "Make 2 invitations" }).click();
  await expect(page.getByRole("dialog", { name: "2 invitations ready" })).toBeVisible();
  const calls = stubs.sent
    .filter((s) => s.method !== "GET")
    .map((s) => `${s.method} ${s.path} ${s.request.postData() ?? ""}`);
  expect(calls).toEqual([
    'POST /api/v1/org/people {"name":"ana","email":"ana@example.com"}',
    `POST /api/v1/w/${ACME}/members {"principal":"usr_anaexamplecom"}`,
    `PUT /api/v1/w/${ACME}/role-bindings/usr_anaexamplecom {"roles":["operator"]}`,
    'POST /api/v1/org/people {"name":"ben","email":"ben@example.com"}',
    `POST /api/v1/w/${ACME}/members {"principal":"usr_benexamplecom"}`,
    `PUT /api/v1/w/${ACME}/role-bindings/usr_benexamplecom {"roles":["operator"]}`,
  ]);
  await expect(page.getByRole("alert")).toHaveCount(0);
});

test("Invite offers every workspace, and data only in those the caller is in", async ({ page }) => {
  // An organization admin gives roles everywhere, but only the members of a workspace find its data: Asha is not in
  // beta.
  const stubs = await open(page, ALL_WORKSPACES);
  await openInvite(page);
  const where = invite(page).getByLabel("Workspace", { exact: true });
  await expect(where.locator("option")).toHaveText(["None yet", "acme", "beta", "samples"]);
  await where.selectOption({ label: "acme" });
  await expect(invite(page).getByRole("combobox", { name: "Data" })).toBeVisible();
  await where.selectOption({ label: "beta" });
  await expect(invite(page).getByRole("radio", { name: /^Viewer/ })).toBeChecked();
  await expect(invite(page).getByRole("combobox", { name: "Data" })).toHaveCount(0);
  await invite(page).getByLabel("Email").fill("ana@example.com");
  await invite(page).getByRole("button", { name: "Make the invitation" }).click();
  await expect(page.getByRole("dialog", { name: "Invitation ready" })).toBeVisible();
  expect(stubs.sent.filter((s) => s.path.endsWith("/members") && s.method === "POST")).toHaveLength(1);
});

test("with one workspace the invitation asks for the role at once and names no workspace", async ({ page }) => {
  await open(page, ONE_WORKSPACE);
  await openInvite(page);
  await expect(invite(page).getByRole("radio")).toHaveCount(3);
  await expect(invite(page).getByLabel("Workspace", { exact: true })).toHaveCount(0);
  await expect(invite(page).getByText("acme")).toHaveCount(0);
});

test("a membership that fails is named with its person, who stays invited; no role is tried without it", async ({
  page,
}) => {
  const stubs = await open(page, {
    ...ONE_WORKSPACE,
    ...joinStubs(["anaexamplecom"]),
    [`POST /api/v1/w/${ACME}/members`]: {
      status: 403,
      json: { error: { code: "permission_denied", message: "you are not an admin of acme", support_id: "s-1" } },
    },
  });
  await openInvite(page);
  await invite(page).getByLabel("Email").fill("ana@example.com");
  await invite(page).getByRole("button", { name: "Make the invitation" }).click();
  const ready = page.getByRole("dialog", { name: "Invitation ready" });
  await expect(ready.getByLabel("Invitation link for ana")).toBeVisible();
  await expect(ready.getByRole("alert")).toContainText("Invited, but not everything was given:");
  await expect(ready.getByRole("alert")).toContainText(/ana@example\.com, .*: you are not an admin of acme/);
  expect(stubs.sent.filter((s) => s.method === "PUT")).toHaveLength(0);
});

test("what is no address is named before anything is sent", async ({ page }) => {
  const stubs = await open(page);
  await openInvite(page);
  const box = invite(page).getByLabel("Email");
  await box.fill("ana@example.com\nBen Okafor\nnot@domain");
  await invite(page).getByRole("button", { name: "Make the invitation" }).click();
  await expect(invite(page).getByText('"Ben Okafor": no email address', { exact: false })).toBeVisible();
  await expect(box).toHaveAttribute("aria-invalid", "true");
  expect(posts(stubs, "/api/v1/org/people")).toHaveLength(0);
});

test("an address already in the organization fails alone and stays in the field", async ({ page }) => {
  await open(page);
  await openInvite(page);
  await invite(page).getByLabel("Email").fill("ana@example.com\nTaken One <taken@example.com>");
  await invite(page).getByRole("button", { name: "Make 2 invitations" }).click();
  const ready = page.getByRole("dialog", { name: "Invitation ready" });
  await expect(ready.getByRole("alert")).toContainText("1 person was not invited:");
  await expect(ready.getByRole("alert")).toContainText("taken@example.com: that address is already a person");
  await ready.getByRole("button", { name: "Done" }).click();
  await openInvite(page);
  await expect(invite(page).getByLabel("Email")).toHaveValue("Taken One <taken@example.com>");
});

test("whoever asks for access says so in their row, and Decide declines it from there", async ({ page }) => {
  const stubs = await open(page, { ...asks(), [`POST ${REQUESTS}/arq_2:decline`]: { json: {} } });
  const row = rows(page).last();
  await expect(row).toContainText("Asks to read Sales overview");
  await row.getByRole("button", { name: "Decide about the request of Priya Shah" }).click();
  const dialog = page.getByRole("dialog", { name: "Priya Shah asks for access" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog.getByLabel("Data")).toHaveValue("Sales overview");
  await expect(dialog.getByText("Open it, without changing it")).toBeVisible();
  await dialog.getByRole("button", { name: "Decline" }).click();
  await expect(page.getByRole("status")).toHaveText("Priya Shah was not given Sales overview.");
  await expect(row).toContainText("needs a new sign-in");
  expect(posts(stubs, `${REQUESTS}/arq_2:decline`)).toHaveLength(1);
});

test("a request for a table shows the reason, and what is opened with it", async ({ page }) => {
  await open(page, asksTable());
  await rows(page).last().getByRole("button", { name: "Decide about the request of Priya Shah" }).click();
  const dialog = page.getByRole("dialog", { name: "Priya Shah asks for access" });
  await expect(dialog).toContainText("I am building the daily report for the desk.");
  await expect(dialog.getByRole("list", { name: "What they get" }).getByRole("listitem")).toHaveText([
    /Read main\.market\.trades\s*Query it in SQL, notebooks and dashboards/,
    /Open main and main\.market\s*Needed to reach it/,
  ]);
});

test("with several workspaces a request says which one it is about", async ({ page }) => {
  const several = Object.fromEntries(Object.entries(asks()).filter(([key]) => key.includes("access-requests")));
  await open(page, several);
  const row = rows(page).last();
  await expect(row).toContainText("Asks to read Sales overview, in acme");
  await row.getByRole("button", { name: "Decide about the request of Priya Shah" }).click();
  await expect(page.getByRole("dialog").getByLabel("Workspace", { exact: true })).toHaveValue("acme");
});

test("an open request behind many answered ones is found, however many pages come first", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, ONE_WORKSPACE);
  const { json } = asks()[`GET ${REQUESTS}`] as { json: { items: object[] } };
  const SCAN = 1000;
  const answered = Array.from({ length: SCAN }, (_, i) =>
    json.items.map((r) => ({ ...r, id: `arq_old_${i}`, state: "declined" })),
  );
  const all = [...answered.flat(), ...json.items];
  // As the server: it reads at most SCAN rows for an answer, and names a next page only when those are more than asked.
  await page.route(
    (url) => url.pathname === REQUESTS,
    async (route) => {
      const asked = new URL(route.request().url()).searchParams;
      const from = Number(asked.get("page_token") ?? "0");
      const size = Number(asked.get("page_size") ?? "50");
      const read = all.slice(from, from + SCAN);
      const more = read.length > size;
      await route.fulfill({
        json: {
          items: read.slice(0, size),
          truncated: !more && from + SCAN < all.length,
          ...(more && { next_page_token: String(from + size) }),
        },
      });
    },
  );
  await page.goto("/org/people");
  await stubs.settled();
  await expect(rows(page).last()).toContainText("Asks to read Sales overview");
});

test("until the frame knows how many workspaces there are, no request is decided and nobody is invited", async ({
  page,
}) => {
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page, { ...ALL_WORKSPACES, [`GET ${REQUESTS}`]: asks()[`GET ${REQUESTS}`] ?? {} });
  const list = Promise.withResolvers<void>();
  await page.route(/\/api\/v1\/org\/workspaces\?page_size=100$/, async (route) => {
    await list.promise;
    await route.fallback();
  });
  const asked = page.waitForResponse((r) => new URL(r.url()).pathname === REQUESTS);
  await page.goto("/org/people");
  await asked;
  await expect(rows(page).last()).toContainText("Priya Shah");
  const every = page.waitForResponse((r) => r.url().includes("/api/v1/org/workspaces?page_size=1000"));
  await openInvite(page);
  await every;
  await expect(invite(page).getByLabel("Email")).toBeVisible();
  await expect(invite(page).getByRole("radio")).toHaveCount(0);
  await expect(page.getByText("Asks to read Sales overview")).toHaveCount(0);
  list.resolve();
  await expect(invite(page).getByLabel("Workspace", { exact: true })).toHaveValue("");
  await expect(rows(page).last()).toContainText("Asks to read Sales overview, in acme");
});

test("a request somebody else has answered says so in the window", async ({ page }) => {
  await open(page, {
    ...asks(),
    [`POST ${REQUESTS}/arq_2:approve`]: {
      status: 409,
      json: { error: { code: "conflict", message: "already decided", support_id: "s-1" } },
    },
  });
  await rows(page).last().getByRole("button").click();
  const dialog = page.getByRole("dialog", { name: "Priya Shah asks for access" });
  await dialog.getByRole("button", { name: "Give access" }).click();
  await expect(dialog.getByRole("alert")).toContainText("Somebody else has answered this already.");
});

test("a person who is not an organization admin is told who sees the people", async ({ page }) => {
  await open(page, {
    "GET /api/v1/org/people": {
      status: 403,
      json: { error: { code: "forbidden", message: "not an organization admin", support_id: "s-1" } },
    },
  });
  await expect(page.getByText("Only an organization admin sees the people")).toBeVisible();
  await expect(page.getByRole("button", { name: "Invite", exact: true })).toHaveCount(0);
});

test("no people: the empty state says how they come in", async ({ page }) => {
  await open(page, { "GET /api/v1/org/people": { json: { items: [] } } });
  await expect(page.getByText("Nobody here yet")).toBeVisible();
});
