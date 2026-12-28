// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// People: the list with Invited, Active and Suspended as words and chips; Invite from a list of emails sends
// one POST per person and shows each link once; Suspend asks once and moves nothing (the jobs keep their owner);
// Restore is one click; Resend gives an invited person a new link; the server's own refusals are said in the page's
// words.
import { expect, test, type Page } from "@playwright/test";
import { nextPoll, NOW, PEOPLE, runningClock, stubApi, WORKSPACE, type Overrides } from "./stubs";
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

/** Opens the person's row menu and picks `item`. */
async function fromMenu(page: Page, name: string, item: string) {
  await page.getByRole("button", { name: `More actions: ${name}` }).click();
  await page.getByRole("menuitem", { name: item }).click();
}

test("the list shows each person's state as a word, their teams, workspaces and last sign-in, the admin as you, and filters by state and text", async ({
  page,
}) => {
  await open(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("People");
  await expect(page.getByText("4 people in the organization.")).toBeVisible();
  const rows = page.getByRole("region", { name: "People" }).getByRole("row");
  await expect(rows).toHaveCount(5);
  await expect(rows.nth(1).getByRole("cell")).toHaveText([
    /^Asha Rao \(you\)\s*asha@example\.com$/,
    /^Active\s*$/,
    "platform",
    /^acme: Admin\s*samples: Member, no role$/,
    "Today",
    "",
  ]);
  await expect(rows.nth(2).getByRole("cell")).toHaveText([
    /^Lena Fischer\s*lena\.fischer@example\.com$/,
    /^Suspended\s*$/,
    "data-eng",
    /^acme: Operator\s*samples: Admin, through data-eng$/,
    "Nov 12, 2026",
    "",
  ]);
  await expect(rows.nth(3).getByRole("cell")).toHaveText([
    /^Meera Kapoor/,
    /^Invited\s*$/,
    "analytics",
    "acme: Viewer",
    "Never",
    "",
  ]);
  await expect(rows.nth(4).getByRole("cell")).toHaveText([
    /^Priya Shah/,
    /^Active\s*Needs a new sign-in$/,
    "analytics, data-eng",
    /^acme: Operator, through data-eng\s*samples: Admin, through data-eng$/,
    "Yesterday",
    "",
  ]);

  const chips = page.getByRole("group", { name: "State" }).getByRole("button");
  await expect(chips).toHaveText(["Any 4", "Invited 1", "Active 2", "Suspended 1"]);
  await chips.filter({ hasText: "Active" }).click();
  await expect(chips.filter({ hasText: "Active" })).toHaveAttribute("aria-pressed", "true");
  await expect(rows).toHaveCount(3);
  await page.getByLabel("Find a person").fill("PRIYA");
  await expect(rows).toHaveCount(2);
  await expect(rows.nth(1)).toContainText("Priya Shah");
  await page.getByLabel("Find a person").fill("meera");
  await expect(page.getByText("Nobody matches")).toBeVisible();
});

test("on a phone, a person with nothing to do has no Actions line", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page);
  const rows = page.getByRole("region", { name: "People" }).locator("tbody tr");
  await expect(rows.filter({ hasText: "Asha Rao" }).locator("td").last()).toBeHidden();
  await expect(rows.filter({ hasText: "Lena Fischer" }).locator("td").last()).toBeVisible();
});

test("Today and Yesterday move on past midnight while the list is open", async ({ page }) => {
  await page.clock.install({ time: new Date(NOW) });
  const stubs = await stubApi(page);
  await page.goto("/org/people");
  await stubs.settled();
  const signIn = (name: string) =>
    page.getByRole("region", { name: "People" }).getByRole("row").filter({ hasText: name }).getByRole("cell").nth(4);
  await expect(signIn("Asha Rao")).toHaveText("Today");
  await expect(signIn("Priya Shah")).toHaveText("Yesterday");
  // 17:41 UTC to 00:01 the next day: the minute tick reads the new day.
  await page.clock.fastForward("06:20:00");
  await expect(signIn("Asha Rao")).toHaveText("Yesterday");
  await expect(signIn("Priya Shah")).toHaveText("Nov 27, 2026");
});

test("a team member added elsewhere shows in the person's teams while the list is open", async ({ page }) => {
  const overrides: Overrides = {};
  await runningClock(page);
  const stubs = await stubApi(page, overrides);
  await page.goto("/org/people");
  await stubs.settled();
  const teams = page.getByRole("region", { name: "People" }).getByRole("row").filter({ hasText: "Asha Rao" });
  await expect(teams.getByRole("cell").nth(2)).toHaveText("platform");
  overrides["GET /api/v1/org/people"] = {
    json: {
      ...PEOPLE,
      items: PEOPLE.items.map((p) =>
        p.name === "Asha Rao"
          ? { ...p, teams: [...p.teams, { id: "team_01jde6x3rgf8xsrbaebxn7q36c", name: "analytics" }] }
          : p,
      ),
    },
  };
  await nextPoll(page);
  await expect(teams.getByRole("cell").nth(2)).toHaveText("analytics, platform");
});

test("Invite sends one POST per line and shows each invitation link once", async ({ page }) => {
  const stubs = await open(page);
  await page.getByRole("button", { name: "Invite", exact: true }).click();
  const box = page.getByLabel("People, one per line");
  await expect(box).toBeFocused();
  // Nothing written: said so before anything is sent.
  await page.getByRole("button", { name: "Invite people" }).click();
  await expect(page.getByText("Enter at least one person, one per line.")).toBeVisible();
  expect(posts(stubs, "/api/v1/org/people")).toHaveLength(0);

  await box.fill("Ana Silva <ana@example.com>\nben@example.com\n\nCarla Diaz, carla@example.com");
  await page.getByRole("button", { name: "Invite 3 people" }).click();
  await expect(page.getByText("3 people added. Copy their links now. They are shown only once.")).toBeVisible();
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
  await expect(page.getByLabel("Invitation link for Ana Silva")).toHaveValue(
    "https://console.example.com/invite/inv-anaexamplecom",
  );
  await expect(page.getByText("The links work once, until Dec 5, 2026.")).toBeVisible();
  await expect(page.getByRole("button", { name: "Copy all links" })).toBeVisible();
  // The list is read again (the page sends that read after it shows the links); Done takes the links off the page for good.
  await expect
    .poll(() => stubs.sent.filter((s) => s.method === "GET" && s.path === "/api/v1/org/people").length)
    .toBeGreaterThan(1);
  await page.getByRole("button", { name: "Done" }).click();
  await expect(page.getByLabel("Invitation link for Ana Silva")).toHaveCount(0);
});

const ANALYTICS = "team_01jde6x3rgf8xsrbaebxn7q36c";
/** acme: the one workspace where Asha (`ME`) is admin. */
const ACME = "ws_01jde6x3rgf8xsrbaebxn7q37a";
const joinStubs = (people: string[]): Overrides =>
  Object.fromEntries(
    people.flatMap((p) => [
      [`PUT /api/v1/w/${ACME}/role-bindings/usr_${p}`, { json: { roles: ["operator"] } }],
      [`POST /api/v1/org/teams/${ANALYTICS}/members`, { status: 201, json: {} }],
      [`POST /api/v1/w/${ACME}/members`, { status: 201, json: {} }],
    ]),
  );

test("Invite joins each person to the chosen teams and workspace with its role, after their 201", async ({ page }) => {
  const stubs = await open(page, joinStubs(["anaexamplecom", "benexamplecom"]));
  await page.getByRole("button", { name: "Invite", exact: true }).click();
  await page.getByLabel("People, one per line").fill("ana@example.com\nben@example.com");
  await page.getByText("More options").click();
  await page.getByRole("checkbox", { name: "analytics" }).check();
  // The role is asked only once a workspace is chosen; Viewer first.
  await expect(page.getByLabel("Role there")).toHaveCount(0);
  await page
    .getByRole("dialog", { name: "Invite people" })
    .getByLabel("Workspace", { exact: true })
    .selectOption({ label: "acme" });
  await expect(page.getByLabel("Role there")).toHaveValue("viewer");
  await page.getByLabel("Role there").selectOption({ label: "Operator" });
  await page.getByRole("button", { name: "Invite 2 people" }).click();
  await expect(page.getByText("2 people added.", { exact: false })).toBeVisible();
  const calls = stubs.sent
    .filter((s) => s.method !== "GET")
    .map((s) => `${s.method} ${s.path} ${s.request.postData() ?? ""}`);
  expect(calls).toEqual([
    'POST /api/v1/org/people {"name":"ana","email":"ana@example.com"}',
    `POST /api/v1/org/teams/${ANALYTICS}/members {"principal":"usr_anaexamplecom"}`,
    `POST /api/v1/w/${ACME}/members {"principal":"usr_anaexamplecom"}`,
    `PUT /api/v1/w/${ACME}/role-bindings/usr_anaexamplecom {"roles":["operator"]}`,
    'POST /api/v1/org/people {"name":"ben","email":"ben@example.com"}',
    `POST /api/v1/org/teams/${ANALYTICS}/members {"principal":"usr_benexamplecom"}`,
    `POST /api/v1/w/${ACME}/members {"principal":"usr_benexamplecom"}`,
    `PUT /api/v1/w/${ACME}/role-bindings/usr_benexamplecom {"roles":["operator"]}`,
  ]);
  await expect(page.getByText("did not join", { exact: false })).toHaveCount(0);
});

test("Invite offers only the workspaces where the caller is admin, directly or through a team", async ({ page }) => {
  // Asha is admin of acme (her own row and her team platform), a member of samples; samples' admin team is not hers,
  // and the organization's other workspace (beta) she holds nothing in: only a workspace's admin adds members there.
  await open(page);
  await page.getByRole("button", { name: "Invite", exact: true }).click();
  await page.getByText("More options").click();
  const choices = page
    .getByRole("dialog", { name: "Invite people" })
    .getByLabel("Workspace", { exact: true })
    .locator("option");
  await expect(choices).toHaveText(["No workspace", "acme"]);
});

test("with one workspace the invitation says what is chosen without its name", async ({ page }) => {
  const stubs = await open(page, { "GET /api/v1/org/workspaces": { json: { items: [WORKSPACE] } } });
  await stubs.idle();
  await page.getByRole("button", { name: "Invite", exact: true }).click();
  await page.getByText("More options").click();
  const invite = page.getByRole("dialog", { name: "Invite people" });
  await invite.getByLabel("Workspace", { exact: true }).selectOption({ label: "The workspace" });
  await invite.getByText("More options").click();
  await expect(invite.locator("summary")).toContainText("The workspace");
  await expect(invite.getByText("acme")).toHaveCount(0);
});

test("a membership that fails is named with its person, who stays added; no role is tried without the workspace", async ({
  page,
}) => {
  const stubs = await open(page, {
    ...joinStubs(["anaexamplecom"]),
    [`POST /api/v1/w/${ACME}/members`]: {
      status: 403,
      json: { error: { code: "permission_denied", message: "you are not an admin of acme", support_id: "s-1" } },
    },
  });
  await page.getByRole("button", { name: "Invite", exact: true }).click();
  await page.getByLabel("People, one per line").fill("ana@example.com");
  await page.getByText("More options").click();
  await page
    .getByRole("dialog", { name: "Invite people" })
    .getByLabel("Workspace", { exact: true })
    .selectOption({ label: "acme" });
  await page.getByRole("button", { name: "Invite 1 person" }).click();
  await expect(page.getByLabel("Invitation link for ana")).toBeVisible();
  const alert = page.getByRole("alert");
  await expect(alert).toContainText("1 person was added but did not join everything chosen:");
  await expect(alert).toContainText("ana <ana@example.com>: workspace acme: you are not an admin of acme");
  expect(stubs.sent.filter((s) => s.method === "PUT")).toHaveLength(0);
});

test("a line without an address is named before anything is sent", async ({ page }) => {
  const stubs = await open(page);
  await page.getByRole("button", { name: "Invite", exact: true }).click();
  await page.getByLabel("People, one per line").fill("ana@example.com\nBen Okafor\nnot@domain");
  await page.getByRole("button", { name: "Invite 1 person" }).click();
  await expect(page.getByText("Fix these lines first:")).toBeVisible();
  await expect(page.getByText('Line 2, "Ben Okafor": no email address')).toBeVisible();
  await expect(page.getByText('Line 3, "not@domain": "not@domain" is not an email address')).toBeVisible();
  await expect(page.getByLabel("People, one per line")).toHaveAttribute("aria-invalid", "true");
  expect(posts(stubs, "/api/v1/org/people")).toHaveLength(0);
});

test("an address already in the organization fails alone and stays in the box", async ({ page }) => {
  await open(page);
  await page.getByRole("button", { name: "Invite", exact: true }).click();
  await page.getByLabel("People, one per line").fill("ana@example.com\nTaken One <taken@example.com>");
  await page.getByRole("button", { name: "Invite 2 people" }).click();
  await expect(page.getByText("1 person added.", { exact: false })).toBeVisible();
  const alert = page.getByRole("alert");
  await expect(alert).toContainText("1 person was not added:");
  await expect(alert).toContainText("Taken One <taken@example.com>: that address is already a person");
  await page.getByRole("button", { name: "Invite", exact: true }).click();
  await expect(page.getByLabel("People, one per line")).toHaveValue("Taken One <taken@example.com>");
});

test("Suspend asks once, naming the person, and moves nothing they own", async ({ page }) => {
  const stubs = await open(page);
  // The admin cannot suspend themselves from here.
  await expect(page.getByRole("button", { name: "More actions: Asha Rao" })).toHaveCount(0);
  await fromMenu(page, "Priya Shah", "Suspend");
  const dialog = page.getByRole("dialog", { name: "Suspend Priya Shah?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("Their jobs keep running and keep their owner.");
  await dialog.getByRole("button", { name: "Suspend" }).click();
  await expect(page.getByText("Priya Shah is suspended.")).toBeVisible();
  const sent = posts(stubs, `/api/v1/org/people/${PEOPLE.items[3]?.id}:deactivate`);
  expect(sent.map((s) => s.request.postDataJSON())).toEqual([{}]);
});

test("Restore is one click", async ({ page }) => {
  const stubs = await open(page);
  await fromMenu(page, "Lena Fischer", "Restore");
  await expect(page.getByText("Lena Fischer is active again.")).toBeVisible();
  expect(posts(stubs, `/api/v1/org/people/${PEOPLE.items[1]?.id}:reactivate`)).toHaveLength(1);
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

test("Resend gives an invited person a new link, shown once", async ({ page }) => {
  const stubs = await open(page);
  await page.getByRole("button", { name: "More actions: Lena Fischer" }).click();
  await expect(page.getByRole("menuitem", { name: "Restore" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "Resend" })).toHaveCount(0);
  await page.keyboard.press("Escape");
  await fromMenu(page, "Meera Kapoor", "Resend");
  const links = page.getByRole("status").filter({ hasText: "A new invitation link for Meera Kapoor." });
  await expect(links).toContainText("The earlier link no longer works");
  await expect(links.getByLabel("Invitation link for Meera Kapoor")).toHaveValue(
    "https://console.example.com/invite/inv-again",
  );
  const resent = posts(stubs, `/api/v1/org/people/${PEOPLE.items[2]?.id}:reinvite`);
  expect(resent).toHaveLength(1);
  expect(resent[0]?.request.headers()["idempotency-key"]).toMatch(/^[0-9a-f-]{36}$/);
  await links.getByRole("button", { name: "Done" }).click();
  await expect(links).toHaveCount(0);
});

test("the server's own refusals are said in the page's words", async ({ page }) => {
  const refuse = (status: number, code: string) => ({
    status,
    json: { error: { code, message: code, support_id: `stub-${status}` } },
  });
  await open(page, {
    [`POST /api/v1/org/people/${PEOPLE.items[2]?.id}:reinvite`]: refuse(409, "person_not_pending"),
    [`POST /api/v1/org/people/${PEOPLE.items[3]?.id}:deactivate`]: refuse(409, "last_admin"),
  });
  await fromMenu(page, "Meera Kapoor", "Resend");
  await expect(page.getByRole("alert")).toHaveText(
    "Meera Kapoor has already accepted the invitation, so there is nothing to resend.",
  );
  await fromMenu(page, "Priya Shah", "Suspend");
  await page.getByRole("dialog", { name: "Suspend Priya Shah?" }).getByRole("button", { name: "Suspend" }).click();
  await expect(page.getByRole("alert")).toHaveText(
    "Priya Shah is the organization's last admin. Make someone else an admin first.",
  );
});
