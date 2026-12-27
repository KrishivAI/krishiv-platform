// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Service principals: the list with the search; New opens the one made, a name another has is refused in the page's
// words; the page with Rename and Delete on If-Match and a 412 said; its tokens, made with the secret shown once
// and revoked after asking; another one's page never shows that secret; an unknown id; no access for a member who
// is not an admin.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { nextPoll, NOW, runningClock, SERVICE_PRINCIPALS, stubApi, WS_ROLES, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const LIST = "/api/v1/org/service-principals";
const CI = SERVICE_PRINCIPALS.items[0]!.id;
const PAGE = `/org/service-principals/${CI}`;
const SUPERSET = SERVICE_PRINCIPALS.items[2]!.id;

/** Delete, in the page's menu. */
async function chooseDelete(page: Page, name: string): Promise<void> {
  await page.getByRole("button", { name: `More actions: ${name}`, exact: true }).click();
  await page.getByRole("menuitem", { name: "Delete", exact: true }).click();
}

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

const sentTo = (stubs: Awaited<ReturnType<typeof open>>, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);

test("the list shows each one's state and when it was made, by name", async ({ page }) => {
  await open(page, "/org/service-principals");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Service principals");
  await expect(
    page.getByText("3 service principals, for programs, jobs and tools that act on their own."),
  ).toBeVisible();
  const rows = page.getByRole("region", { name: "Service principals" }).getByRole("row");
  await expect(rows).toHaveCount(4);
  await expect(rows.nth(1).getByRole("cell")).toHaveText(["ci-deploy", "Active", "Sep 15, 2026"]);
  await expect(rows.nth(2).getByRole("cell")).toHaveText(["legacy-export", "Suspended", "Sep 2, 2026"]);
  await expect(rows.nth(1).getByRole("link")).toHaveAttribute("href", PAGE);
});

test("the search keeps the names that hold the text, and says when none does", async ({ page }) => {
  await open(page, "/org/service-principals");
  const search = page.getByRole("searchbox", { name: "Find a service principal" });
  await search.fill("SUPER");
  await expect(page.getByRole("region", { name: "Service principals" }).getByRole("link")).toHaveText(["superset"]);
  await search.fill("nobody");
  await expect(page.getByText("No service principal matches")).toBeVisible();
});

test("New checks the name, sends it once with an Idempotency-Key and opens the one made", async ({ page }) => {
  const made = { ...SERVICE_PRINCIPALS.items[2], id: "sp_01jde6x3rgf8xsrbaebxn7q3az", name: "finance" };
  const stubs = await open(page, "/org/service-principals", {
    [`GET ${LIST}/${made.id}`]: { json: made },
    [`GET ${LIST}/${made.id}/tokens`]: { json: { items: [] } },
  });
  await page.getByRole("button", { name: "New service principal" }).click();
  const name = page.getByRole("textbox", { name: "Name" });
  await expect(name).toBeFocused();
  await page.getByRole("button", { name: "Create service principal" }).click();
  await expect(page.getByText("Enter a name.")).toBeVisible();
  await expect(name).toBeFocused();
  expect(sentTo(stubs, "POST", LIST)).toHaveLength(0);
  await name.fill("  finance  ");
  await page.getByRole("button", { name: "Create service principal" }).click();
  await expect(page).toHaveURL(`/org/service-principals/${made.id}`);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("finance");
  await expect(page.getByText("Create one for the program that signs in as this service principal.")).toBeVisible();
  const sent = sentTo(stubs, "POST", LIST);
  expect(sent.map((s) => s.request.postDataJSON())).toEqual([{ name: "finance" }]);
  expect(await sent[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
});

test("a name another has, in any case, is refused in the page's words and stays in the box", async ({ page }) => {
  await open(page, "/org/service-principals");
  await page.getByRole("button", { name: "New service principal" }).click();
  await page.getByRole("textbox", { name: "Name" }).fill("Superset");
  await page.getByRole("button", { name: "Create service principal" }).click();
  await expect(page.getByRole("alert")).toHaveText(
    "There is already a service principal named Superset. Pick another name.",
  );
  await expect(page.getByRole("textbox", { name: "Name" })).toHaveValue("Superset");
});

test("none yet is said; a member who is not an admin is told who manages them", async ({ page }) => {
  const overrides: Overrides = { [`GET ${LIST}`]: { json: { items: [] } } };
  await open(page, "/org/service-principals", overrides);
  await expect(page.getByText("No service principals yet")).toBeVisible();
  overrides[`GET ${LIST}`] = { status: 403, json: ERROR("forbidden") };
  overrides[`GET ${LIST}/${CI}`] = { status: 403, json: ERROR("forbidden") };
  await page.reload();
  await expect(page.getByText("Only organization admins manage service principals")).toBeVisible();
  await expect(page.getByRole("button", { name: "New service principal" })).toHaveCount(0);
  await page.goto(PAGE);
  await expect(page.getByText("Only organization admins manage service principals")).toBeVisible();
});

test("an unknown id is said, with the way back", async ({ page }) => {
  await open(page, "/org/service-principals/sp_gone");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("No such service principal");
  await expect(page.getByRole("link", { name: "All service principals" })).toHaveAttribute(
    "href",
    "/org/service-principals",
  );
});

test("Rename sends the name with If-Match and says it is done", async ({ page }) => {
  const stubs = await open(page, PAGE);
  await page.getByRole("button", { name: "Rename" }).click();
  const name = page.getByRole("textbox", { name: "New name" });
  await name.fill("SUPERSET");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toHaveText(
    "There is already a service principal named SUPERSET. Pick another name.",
  );
  await name.fill("ci-release");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText("Renamed to ci-release.")).toBeVisible();
  const sent = sentTo(stubs, "PATCH", `${LIST}/${CI}`).at(-1);
  expect(sent?.request.postDataJSON()).toEqual({ name: "ci-release" });
  expect(sent?.request.headers()["if-match"]).toBe('"3"');
});

test("a rename or a delete of one changed since it was read says so", async ({ page }) => {
  await open(page, PAGE, {
    [`PATCH ${LIST}/${CI}`]: { status: 412, json: ERROR("precondition_failed") },
    [`DELETE ${LIST}/${CI}`]: { status: 412, json: ERROR("precondition_failed") },
  });
  await page.getByRole("button", { name: "Rename" }).click();
  await page.getByRole("textbox", { name: "New name" }).fill("ci-release");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toContainText("Someone else changed ci-deploy while you were renaming it.");
  await expect(page.getByRole("textbox", { name: "New name" })).toHaveValue("ci-release");
  await page.getByRole("button", { name: "Cancel" }).click();
  await chooseDelete(page, "ci-deploy");
  await fitsEverywhere(page, page.getByRole("dialog"), { modal: true });
  await page.getByRole("dialog").getByRole("button", { name: "Delete" }).click();
  await expect(page.getByRole("alert")).toContainText("Someone else changed ci-deploy since you opened it.");
});

test("after a stale rename the next save sends the version read again, with the typed name", async ({ page }) => {
  const key = `PATCH ${LIST}/${CI}`;
  const overrides: Overrides = { [key]: { status: 412, json: ERROR("precondition_failed") } };
  const stubs = await open(page, PAGE, overrides);
  await page.getByRole("button", { name: "Rename" }).click();
  await page.getByRole("textbox", { name: "New name" }).fill("ci-release");
  overrides[`GET ${LIST}/${CI}`] = { json: { ...SERVICE_PRINCIPALS.items[0], version: 9 } };
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toContainText("Someone else changed ci-deploy");
  delete overrides[key];
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText("Renamed to ci-release.")).toBeVisible();
  const sent = sentTo(stubs, "PATCH", `${LIST}/${CI}`);
  expect(sent.map((x) => x.request.headers()["if-match"])).toEqual(['"3"', '"9"']);
});

test("a rename sends the version read when the form opened, though a background read moved it since", async ({
  page,
}) => {
  const key = `PATCH ${LIST}/${CI}`;
  const overrides: Overrides = {};
  await runningClock(page);
  const stubs = await stubApi(page, overrides);
  await page.goto(PAGE);
  await stubs.settled();
  await page.getByRole("button", { name: "Rename" }).click();
  await page.getByRole("textbox", { name: "New name" }).fill("ci-release");
  // Another admin renames it: the next poll reads it again at version 9 under the open form.
  overrides[`GET ${LIST}/${CI}`] = { json: { ...SERVICE_PRINCIPALS.items[0], name: "ci-prod", version: 9 } };
  overrides[key] = { status: 412, json: ERROR("precondition_failed") };
  await nextPoll(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("ci-prod");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toContainText("Someone else changed ci-prod");
  await expect(page.getByRole("textbox", { name: "New name" })).toHaveValue("ci-release");
  expect(sentTo(stubs, "PATCH", `${LIST}/${CI}`).map((x) => x.request.headers()["if-match"])).toEqual(['"3"']);
});

test("a delete that ends after its page was left removes that one and stays on the page now open", async ({ page }) => {
  const stubs = await open(page, `/org/service-principals/${SUPERSET}`);
  let release = () => {};
  const held = new Promise<void>((r) => (release = r));
  await page.route(`**${LIST}/${CI}`, async (route) => {
    if (route.request().method() !== "DELETE") return route.fallback();
    await held;
    await route.fallback();
  });
  await page.getByRole("link", { name: "Service principals" }).first().click();
  await page.getByRole("region", { name: "Service principals" }).getByRole("link", { name: "ci-deploy" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("ci-deploy");
  await chooseDelete(page, "ci-deploy");
  const deleting = page.waitForRequest((r) => r.method() === "DELETE");
  await page.getByRole("dialog").getByRole("button", { name: "Delete" }).click();
  await deleting;
  await page.evaluate(() => history.go(-2));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("superset");
  const reads = sentTo(stubs, "GET", `${LIST}/${CI}`).length;
  const lists = sentTo(stubs, "GET", LIST).length;
  release();
  await expect.poll(() => sentTo(stubs, "DELETE", `${LIST}/${CI}`).length).toBe(1);
  await stubs.settled();
  await expect(page).toHaveURL(`/org/service-principals/${SUPERSET}`);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("superset");
  // The deleted one's page and the list are read again when next shown, not taken from the cache.
  await page.getByRole("link", { name: "Service principals" }).first().click();
  await expect.poll(() => sentTo(stubs, "GET", LIST).length).toBe(lists + 1);
  await page.getByRole("region", { name: "Service principals" }).getByRole("link", { name: "ci-deploy" }).click();
  await expect.poll(() => sentTo(stubs, "GET", `${LIST}/${CI}`).length).toBe(reads + 1);
});

test("Delete asks once, naming it and what goes with it, then returns to the list", async ({ page }) => {
  const stubs = await open(page, PAGE);
  await chooseDelete(page, "ci-deploy");
  const dialog = page.getByRole("dialog", { name: "Delete the service principal ci-deploy?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("Its tokens stop working at once, and its roles and grants go with it.");
  expect(sentTo(stubs, "DELETE", `${LIST}/${CI}`)).toHaveLength(0);
  await dialog.getByRole("button", { name: "Delete" }).click();
  await expect(page).toHaveURL("/org/service-principals");
  const sent = sentTo(stubs, "DELETE", `${LIST}/${CI}`);
  expect(sent).toHaveLength(1);
  expect(sent[0]?.request.headers()["if-match"]).toBe('"3"');
});

test("Suspend asks once, then says so, and its tokens are read again", async ({ page }) => {
  const one = SERVICE_PRINCIPALS.items[0]!;
  const suspended = { ...one, deactivated: true, version: one.version + 1 };
  const stubs = await open(page, PAGE, {
    [`GET ${LIST}/${CI}`]: [{ json: one }, { json: suspended }],
    [`POST ${LIST}/${CI}:deactivate`]: { json: suspended },
  });
  await expect(page.getByRole("button", { name: "Reactivate" })).toHaveCount(0);
  await page.getByRole("button", { name: "Suspend" }).click();
  const dialog = page.getByRole("dialog", { name: "Suspend the service principal ci-deploy?" });
  await expect(dialog).toContainText("Its tokens are deleted and what uses them stops. Its roles and grants are kept.");
  await fitsEverywhere(page, dialog, { modal: true });
  const post = `${LIST}/${CI}:deactivate`;
  expect(sentTo(stubs, "POST", post)).toHaveLength(0);
  const reads = sentTo(stubs, "GET", `${LIST}/${CI}/tokens`).length;
  await dialog.getByRole("button", { name: "Suspend" }).click();
  await expect(dialog).toBeHidden();
  await expect(page.getByText("ci-deploy is suspended. Its tokens are deleted.")).toBeVisible();
  await expect(page.getByText("This service principal is suspended. It cannot sign in or use anything.")).toBeVisible();
  await fitsEverywhere(page, page.getByRole("main"));
  await expect(page.getByRole("button", { name: "Reactivate" })).toBeVisible();
  const sent = sentTo(stubs, "POST", post);
  expect(sent).toHaveLength(1);
  expect(await sent[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
  await expect.poll(() => sentTo(stubs, "GET", `${LIST}/${CI}/tokens`).length).toBeGreaterThan(reads);
});

test("Reactivate asks nothing and says a new token is needed", async ({ page }) => {
  const one = SERVICE_PRINCIPALS.items[0]!;
  const stubs = await open(page, PAGE, {
    [`GET ${LIST}/${CI}`]: [{ json: { ...one, deactivated: true } }, { json: one }],
  });
  await page.getByRole("button", { name: "Reactivate" }).click();
  await expect(page.getByText("ci-deploy is active again. Give it a new token.")).toBeVisible();
  await expect(page.getByRole("button", { name: "Suspend" })).toBeVisible();
  expect(sentTo(stubs, "POST", `${LIST}/${CI}:reactivate`)).toHaveLength(1);
});

test("a refused suspend is said and leaves it active", async ({ page }) => {
  await open(page, PAGE, { [`POST ${LIST}/${CI}:deactivate`]: { status: 403, json: ERROR("forbidden") } });
  await page.getByRole("button", { name: "Suspend" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Suspend" }).click();
  await expect(page.getByRole("alert")).toContainText("ci-deploy was not suspended");
  await expect(page.getByRole("dialog")).toBeHidden();
  await expect(page.getByRole("button", { name: "Suspend" })).toBeVisible();
});

test("Access lists the workspaces where it has a role, and says when there are none", async ({ page }) => {
  const binding = {
    id: CI,
    principal: { id: CI, kind: "service_principal", name: "ci-deploy" },
    name: "ci-deploy",
    roles: ["operator"],
  };
  await open(page, `${PAGE}?tab=access`, {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/role-bindings": { json: { items: [...WS_ROLES.items, binding] } },
  });
  const rows = page.getByRole("region", { name: "Workspace roles of ci-deploy" }).getByRole("row");
  await expect(rows).toHaveCount(2);
  await expect(rows.nth(1).getByRole("cell")).toHaveText(["acme", "Operator"]);
  await expect(rows.nth(1).getByRole("link")).toHaveAttribute("href", "/w/acme/access");
  await page.goto(`/org/service-principals/${SUPERSET}?tab=access`);
  await expect(page.getByText("It has no role in any workspace.")).toBeVisible();
});

test("its tokens are listed", async ({ page }) => {
  await open(page, PAGE);
  const rows = page.getByRole("region", { name: "Tokens of ci-deploy" }).getByRole("row");
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(1).getByRole("cell")).toHaveText([
    "github-actions ksat_5be0…",
    "Read and run jobs, acme",
    /^Nov 28, 2026, .*, krishiv CLI 0\.3$/,
    "Jan 12, 2027",
    "",
  ]);
});

test("New token is made for this one with an Idempotency-Key; its secret is shown once, here only", async ({
  page,
}) => {
  const stubs = await open(page, PAGE);
  await page.getByRole("button", { name: "New token" }).click();
  await expect(page.getByRole("textbox", { name: "Name" })).toBeFocused();
  await page.getByRole("button", { name: "Help: Access" }).click();
  await expect(page.getByText("Never more than the service principal may do itself.")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog", { name: "New token" })).toBeVisible();
  await expect(page.getByLabel("Workspace", { exact: true }).getByRole("option").first()).toHaveText(
    "Every workspace it can use",
  );
  await page.getByRole("textbox", { name: "Name" }).fill("release");
  await page.getByRole("button", { name: "Create token" }).click();
  const secret = page.getByLabel("The token's secret");
  await expect(secret).toHaveValue("ksat_example_example_example");
  const sent = sentTo(stubs, "POST", `${LIST}/${CI}/tokens`);
  expect(sent.map((s) => s.request.postDataJSON())).toEqual([
    { name: "release", scope: "read", expires_at: new Date(Date.parse(NOW) + 90 * 86_400_000).toISOString() },
  ]);
  expect(await sent[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
  // The list is read again, and the person's own tokens are not touched.
  await expect.poll(() => sentTo(stubs, "GET", `${LIST}/${CI}/tokens`).length).toBe(2);
  expect(stubs.sent.some((s) => s.path === "/api/v1/me/tokens")).toBe(false);
  // Leaving drops the secret: another service principal's page does not have it, nor this one's on the way back.
  await page.getByRole("link", { name: "Service principals" }).first().click();
  await page.getByRole("region", { name: "Service principals" }).getByRole("link", { name: "superset" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("superset");
  await expect(secret).toHaveCount(0);
  await page.goBack();
  await page.goBack();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("ci-deploy");
  await expect(secret).toHaveCount(0);
});

test("a secret on the page outlives a later read of the service principal that fails", async ({ page }) => {
  const overrides: Overrides = {};
  const stubs = await open(page, PAGE, overrides);
  await page.getByRole("button", { name: "New token" }).click();
  await page.getByRole("textbox", { name: "Name" }).fill("release");
  await page.getByRole("button", { name: "Create token" }).click();
  const secret = page.getByLabel("The token's secret");
  await expect(secret).toHaveValue("ksat_example_example_example");
  overrides[`GET ${LIST}/${CI}`] = { status: 503, json: ERROR("unavailable") };
  const reads = () => sentTo(stubs, "GET", `${LIST}/${CI}`).length;
  const before = reads();
  await page.getByRole("button", { name: "Rename" }).click();
  await page.getByRole("textbox", { name: "New name" }).fill("ci-deploy-2");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("button", { name: "Try again" })).toBeVisible({ timeout: 10_000 });
  expect(reads()).toBeGreaterThan(before);
  await expect(secret).toHaveValue("ksat_example_example_example");
  delete overrides[`GET ${LIST}/${CI}`];
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(page.getByRole("button", { name: "Try again" })).toHaveCount(0);
  await expect(secret).toHaveValue("ksat_example_example_example");
});

test("Tokens and Trust rules are tabs with their own address; a new secret is still there on the way back", async ({
  page,
}) => {
  await open(page, PAGE);
  const tabs = page.getByRole("navigation", { name: "Views of the service principal" });
  await expect(tabs.getByRole("link", { name: "Tokens" })).toHaveAttribute("aria-current", "page");
  await expect(page.getByRole("button", { name: "New trust rule" })).toHaveCount(0);
  await page.getByRole("button", { name: "New token" }).click();
  await page.getByRole("textbox", { name: "Name" }).fill("release");
  await page.getByRole("button", { name: "Create token" }).click();
  const secret = page.getByLabel("The token's secret");
  await expect(secret).toBeVisible();
  await tabs.getByRole("link", { name: "Trust rules" }).click();
  await expect(page).toHaveURL(`${PAGE}?tab=trust-rules`);
  await expect(page.getByRole("button", { name: "New trust rule" })).toBeVisible();
  await expect(secret).toBeHidden();
  await tabs.getByRole("link", { name: "Tokens" }).click();
  await expect(page).toHaveURL(PAGE);
  await expect(secret).toHaveValue("ksat_example_example_example");
});

test("Back while a trust rule's Delete asks closes the question with its tab, and the page can be used", async ({
  page,
}) => {
  await open(page, PAGE);
  const tabs = page.getByRole("navigation", { name: "Views of the service principal" });
  await tabs.getByRole("link", { name: "Trust rules" }).click();
  await page
    .getByRole("button", { name: /^Delete the trust rule/ })
    .first()
    .click();
  await expect(page.getByRole("dialog")).toBeVisible();
  await page.goBack();
  await expect(page).toHaveURL(PAGE);
  await expect(page.locator("dialog[open]")).toHaveCount(0);
  await page.getByRole("button", { name: "New token" }).click();
  await expect(page.getByRole("textbox", { name: "Name" })).toBeVisible();
  await page.goForward();
  await expect(page.getByRole("button", { name: "New trust rule" })).toBeVisible();
  await expect(page.locator("dialog[open]")).toHaveCount(0);

  // Hidden before the browser has drawn it: opened and left in one step.
  await page.goBack();
  await expect(page.getByRole("button", { name: "New token" })).toBeVisible();
  await page.evaluate(() => {
    const press = (what: string, words: string) => {
      const one = [...document.querySelectorAll<HTMLElement>(what)].find((e) => e.textContent?.trim() === words);
      if (!one) throw new Error(`no ${words}`);
      one.click();
    };
    press("button", "New token");
    press("a", "Trust rules");
  });
  await expect(page.getByRole("button", { name: "New trust rule" })).toBeVisible();
  await expect(page.locator("dialog[open]")).toHaveCount(0);
});

test("a page that goes to another service principal shows nothing a rename or a delete of the first answered", async ({
  page,
}) => {
  await open(page, `/org/service-principals/${SUPERSET}`, {
    [`DELETE ${LIST}/${CI}`]: { status: 412, json: ERROR("precondition_failed") },
  });
  await page.getByRole("link", { name: "Service principals" }).first().click();
  await page.getByRole("region", { name: "Service principals" }).getByRole("link", { name: "ci-deploy" }).click();
  await page.getByRole("button", { name: "Rename" }).click();
  await page.getByRole("textbox", { name: "New name" }).fill("ci-release");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText("Renamed to ci-release.")).toBeVisible();
  await page.getByRole("button", { name: /^More actions: ci-/ }).click();
  await page.getByRole("menuitem", { name: "Delete", exact: true }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Delete" }).click();
  await expect(page.getByRole("alert")).toContainText("since you opened it");
  // Straight to the other's page, which is cached: the same page instance, without the list between.
  await page.evaluate(() => history.go(-2));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("superset");
  await expect(page.getByRole("alert")).toHaveCount(0);
  await expect(page.getByText("Renamed to ci-release.")).toHaveCount(0);
});

test("a page that goes from one service principal to another shows no secret of the first", async ({ page }) => {
  await open(page, `/org/service-principals/${SUPERSET}`);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("superset");
  await page.getByRole("link", { name: "Service principals" }).first().click();
  await page.getByRole("region", { name: "Service principals" }).getByRole("link", { name: "ci-deploy" }).click();
  await page.getByRole("button", { name: "New token" }).click();
  await page.getByRole("textbox", { name: "Name" }).fill("release");
  await page.getByRole("button", { name: "Create token" }).click();
  const secret = page.getByLabel("The token's secret");
  await expect(secret).toHaveValue("ksat_example_example_example");
  // Straight to the other's page, which is cached: the same page instance, without the list between.
  await page.evaluate(() => history.go(-2));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("superset");
  await expect(secret).toHaveCount(0);
});

/** Picks Revoke in a token's "…" menu. */
async function askRevoke(page: Page, token: string) {
  await page.getByRole("button", { name: `More actions: ${token}` }).click();
  await page.getByRole("menuitem", { name: "Revoke", exact: true }).click();
}

test("Revoke asks once, naming the token, then sends the DELETE; a refusal is said", async ({ page }) => {
  const stubs = await open(page, PAGE, {
    [`DELETE ${LIST}/${CI}/tokens/tok_01jde6x3rgf8xsrbaebxn7q3bb`]: { status: 500, json: ERROR("internal") },
  });
  await askRevoke(page, "github-actions");
  const dialog = page.getByRole("dialog", { name: "Revoke github-actions?" });
  await dialog.getByRole("button", { name: "Revoke" }).click();
  await expect(page.getByText("github-actions is revoked.")).toBeVisible();
  expect(sentTo(stubs, "DELETE", `${LIST}/${CI}/tokens/tok_01jde6x3rgf8xsrbaebxn7q3bc`)).toHaveLength(1);
  await askRevoke(page, "staging");
  await page.getByRole("dialog").getByRole("button", { name: "Revoke" }).click();
  await expect(page.getByText(/^staging was not revoked\./)).toBeVisible();
});

test("a team's service principal links to its page", async ({ page }) => {
  await open(page, "/org/teams/team_01jde6x3rgf8xsrbaebxn7q36b");
  await expect(page.getByRole("link", { name: "ci-deploy" })).toHaveAttribute("href", PAGE);
});

test("a rename that answers after its form was closed and opened again leaves the new form open", async ({ page }) => {
  const stubs = await open(page, `/org/service-principals/${SUPERSET}`);
  let release = () => {};
  const held = new Promise<void>((r) => (release = r));
  await page.route(`**${LIST}/${CI}`, async (route) => {
    if (route.request().method() !== "PATCH") return route.fallback();
    await held;
    await route.fallback();
  });
  await page.getByRole("link", { name: "Service principals" }).first().click();
  await page.getByRole("region", { name: "Service principals" }).getByRole("link", { name: "ci-deploy" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("ci-deploy");
  await page.getByRole("button", { name: "Rename" }).click();
  await page.getByRole("textbox", { name: "New name" }).fill("ci-release");
  const renaming = page.waitForRequest((r) => r.method() === "PATCH");
  await page.getByRole("button", { name: "Save" }).click();
  await renaming;
  // To the other one's page and back (the same page instance), then Rename again.
  await page.evaluate(() => history.go(-2));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("superset");
  await page.evaluate(() => history.go(2));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("ci-deploy");
  await page.getByRole("button", { name: "Rename" }).click();
  const name = page.getByRole("textbox", { name: "New name" });
  await name.fill("ci-main");
  release();
  await expect.poll(() => sentTo(stubs, "PATCH", `${LIST}/${CI}`).length).toBe(1);
  await stubs.settled();
  await expect(page.getByText("Renamed to ci-release.")).toBeVisible();
  await expect(name).toHaveValue("ci-main");
  // The reopened form saves on top of the first save's answer (version 4), not of the read before it.
  await page.getByRole("button", { name: "Save" }).click();
  await expect.poll(() => sentTo(stubs, "PATCH", `${LIST}/${CI}`).length).toBe(2);
  expect(sentTo(stubs, "PATCH", `${LIST}/${CI}`)[1]?.request.headers()["if-match"]).toBe('"4"');
});
