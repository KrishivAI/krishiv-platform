// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Webhooks (`/w/{ws}/settings/webhooks`): the list and what stopped each; New, Edit, Pause, Resume, Take over and
// Delete with what each sends; the signing secret is shown once and then is nowhere; a 412, a server with no store
// for the secret and a lost answer said in the page's words; the deliveries.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { ME, NOW, stubApi, WEBHOOKS, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const PATH = "/w/acme/settings/webhooks";
const [DEPLOYS, PAGER, AUDIT] = WEBHOOKS.items;
const SECRET = "whsec_example_example_example";
const MADE = { ...DEPLOYS, id: "whk_new", name: "alerts", version: 1, signing_secret: SECRET };

async function open(page: Page, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(PATH);
  await stubs.settled();
  return stubs;
}
const sentTo = (stubs: Awaited<ReturnType<typeof open>>, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);
const row = (page: Page, name: string) => page.getByRole("region", { name: "Webhooks" }).getByRole("row", { name });
const more = (page: Page, name: string) => page.getByRole("button", { name: `More actions: ${name}`, exact: true });
async function press(page: Page, action: string, name: string) {
  await more(page, name).click();
  await page.getByRole("menuitem", { name: action, exact: true }).click();
}

async function make(page: Page, name = "alerts") {
  await page.getByRole("button", { name: "New webhook" }).click();
  const form = page.getByRole("dialog", { name: "New webhook" });
  await form.getByRole("textbox", { name: "Name" }).fill(name);
  await form.getByRole("textbox", { name: "Address" }).fill("https://hooks.acme.example/alerts");
  await form.getByRole("checkbox", { name: "A run changes state" }).check();
  await form.getByRole("button", { name: "Create webhook" }).click();
  return form;
}

/** The secret is nowhere a person, another page or a later visit could read it. */
async function nowhere(page: Page) {
  const found = await page.evaluate((secret) => {
    const fields = [...document.querySelectorAll<HTMLInputElement>("input, textarea")].map((f) => f.value);
    const kept = [localStorage, sessionStorage].map((s) => JSON.stringify(s));
    return [document.documentElement.outerHTML, location.href, JSON.stringify(history.state), ...fields, ...kept].some(
      (text) => text?.includes(secret),
    );
  }, SECRET);
  expect(found).toBe(false);
}

test("the list shows where each webhook sends, what it sends and why the server stopped it", async ({ page }) => {
  await open(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Webhooks");
  await expect(row(page, "deploys")).toContainText("https://hooks.acme.example/krishiv");
  await expect(row(page, "deploys")).toContainText("table.committed");
  await expect(row(page, "deploys")).toContainText("Sending");
  await expect(row(page, "pager")).toContainText("did not accept an event for 24 hours");
  await expect(row(page, "audit_feed")).toContainText("Its owner is no longer an active member");
});

test("the workspace's settings offer no way to the page while no webhook can be made", async ({ page }) => {
  // `WEBHOOKS_SERVED` (src/lib/webhooks/served.ts) is false until the server can make one; then the link comes back.
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page);
  await page.goto("/w/acme/settings");
  await stubs.settled();
  await expect(page.getByRole("heading", { name: "Settings", level: 1 })).toBeVisible();
  await expect(page.getByRole("main").getByRole("link", { name: "Webhooks" })).toHaveCount(0);
});

test("a new webhook's signing secret is shown until Done, and then is nowhere", async ({ page }) => {
  const stubs = await open(page, { [`POST ${W}/webhooks`]: { status: 201, json: MADE } });
  const form = await make(page);
  const secret = page.getByLabel("Signing secret of alerts");
  await expect(secret).toHaveValue(SECRET);
  await expect(secret).toBeFocused();
  await expect(form).toHaveCount(0);
  const sent = sentTo(stubs, "POST", `${W}/webhooks`);
  expect(sent).toHaveLength(1);
  expect(sent[0]?.request.postDataJSON()).toEqual({
    name: "alerts",
    url: "https://hooks.acme.example/alerts",
    events: ["run.state"],
  });
  // Keyed, as openapi.json marks it: the server frees the key without storing this answer, so the secret is not kept.
  expect(sent[0]?.request.headers()["idempotency-key"]).toMatch(/^[0-9a-f-]{36}$/);
  await page.getByRole("button", { name: "Done" }).click();
  await expect(page.getByRole("button", { name: "New webhook" })).toBeFocused();
  await nowhere(page);
});

test("making a second webhook keeps the first one's secret on the page", async ({ page }) => {
  const overrides: Overrides = { [`POST ${W}/webhooks`]: { status: 201, json: MADE } };
  await open(page, overrides);
  await make(page);
  await expect(page.getByLabel("Signing secret of alerts")).toHaveValue(SECRET);
  const second = { ...MADE, id: "whk_two", name: "second", signing_secret: "whsec_other_example_example" };
  overrides[`POST ${W}/webhooks`] = { status: 201, json: second };
  await make(page, "second");
  await expect(page.getByLabel("Signing secret of second")).toHaveValue(second.signing_secret);
  await expect(page.getByLabel("Signing secret of alerts")).toHaveValue(SECRET);
});

test("the form names what is wrong before it sends anything", async ({ page }) => {
  const stubs = await open(page);
  await page.getByRole("button", { name: "New webhook" }).click();
  const form = page.getByRole("dialog", { name: "New webhook" });
  await expect(form.getByRole("textbox", { name: "Name" })).toBeFocused();
  await form.getByRole("textbox", { name: "Address" }).fill("http://hooks.acme.example");
  await form.getByRole("button", { name: "Create webhook" }).click();
  await expect(form.getByText("Enter a name for the webhook.")).toBeVisible();
  await expect(form.getByText("Enter a full address that starts with https://.")).toBeVisible();
  await expect(form.getByText("Choose at least one event.")).toBeVisible();
  await expect(form.getByRole("textbox", { name: "Name" })).toBeFocused();
  expect(sentTo(stubs, "POST", `${W}/webhooks`)).toHaveLength(0);
});

test("a server that cannot keep a secret says nothing was made; a lost answer says to look", async ({ page }) => {
  const overrides: Overrides = { [`POST ${W}/webhooks`]: { status: 503, json: ERROR("unavailable") } };
  await open(page, overrides);
  const form = await make(page);
  await expect(form.getByRole("alert")).toContainText("Nothing was created");
  await expect(form.getByRole("textbox", { name: "Name" })).toHaveValue("alerts");
  overrides[`POST ${W}/webhooks`] = { status: 502, json: {} };
  await form.getByRole("button", { name: "Create webhook" }).click();
  await expect(form.getByRole("alert")).toContainText("may or may not be created");
});

test("an edit keeps event types it does not list, and loads a newer version first", async ({ page }) => {
  const path = `${W}/webhooks/${PAGER.id}`;
  const overrides: Overrides = { [`PATCH ${path}`]: { status: 412, json: ERROR("precondition_failed") } };
  const stubs = await open(page, overrides);
  await press(page, "Edit", "pager");
  const form = page.getByRole("dialog", { name: "Edit pager" });
  await expect(form.getByRole("textbox", { name: "Other event types" })).toHaveValue("beta.signal");
  await form.getByRole("textbox", { name: "Address" }).fill("https://mine.acme.example");
  await form.getByRole("button", { name: "Save" }).click();
  await expect(form.getByRole("alert")).toContainText("Someone changed pager");

  overrides[`GET ${W}/webhooks`] = { status: 403, json: ERROR("permission_denied") };
  await form.getByRole("button", { name: "Load the current version" }).click();
  await expect(form.getByRole("alert")).toContainText("could not be read");
  await expect(form.getByRole("textbox", { name: "Address" })).toHaveValue("https://mine.acme.example");

  const theirs = { ...PAGER, url: "https://theirs.acme.example", version: 8 };
  overrides[`GET ${W}/webhooks`] = { json: { items: [DEPLOYS, theirs, AUDIT] } };
  overrides[`PATCH ${path}`] = { json: { ...theirs, version: 9 } };
  await form.getByRole("button", { name: "Load the current version" }).click();
  await expect(form.getByRole("textbox", { name: "Address" })).toHaveValue("https://theirs.acme.example");
  await form.getByRole("checkbox", { name: "A query changes state" }).check();
  await form.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("status").getByText("Saved pager.")).toBeVisible();
  const sent = sentTo(stubs, "PATCH", path);
  expect(sent.map((s) => s.request.headers()["if-match"])).toEqual(['"7"', '"8"']);
  expect(sent[1]?.request.postDataJSON()).toEqual({
    name: "pager",
    url: "https://theirs.acme.example",
    events: ["run.state", "query.state", "beta.signal"],
  });
});

test("Pause, Resume and Take over send the state, and Take over the new owner too", async ({ page }) => {
  const stubs = await open(page, {
    [`PATCH ${W}/webhooks/${DEPLOYS.id}`]: { json: { ...DEPLOYS, state: "paused" } },
    [`PATCH ${W}/webhooks/${PAGER.id}`]: { json: { ...PAGER, state: "active" } },
    [`PATCH ${W}/webhooks/${AUDIT.id}`]: { status: 412, json: ERROR("precondition_failed") },
  });
  await press(page, "Pause", "deploys");
  await expect(page.getByRole("status").getByText("Paused deploys.")).toBeVisible();
  await press(page, "Resume", "pager");
  await expect(page.getByRole("status").getByText("Resumed pager.")).toBeVisible();
  await press(page, "Take over", "audit_feed");
  await expect(page.getByRole("alert")).toContainText("audit_feed changed in the meantime");
  const body = (id: string) => sentTo(stubs, "PATCH", `${W}/webhooks/${id}`)[0]?.request.postDataJSON();
  expect(body(DEPLOYS.id)).toEqual({ state: "paused" });
  expect(body(PAGER.id)).toEqual({ state: "active" });
  expect(body(AUDIT.id)).toEqual({ state: "active", owner: ME.id });
});

test("Delete asks for the name and sends the version", async ({ page }) => {
  const path = `${W}/webhooks/${DEPLOYS.id}`;
  const stubs = await open(page, { [`DELETE ${path}`]: { status: 204 } });
  await press(page, "Delete", "deploys");
  const dialog = page.getByRole("dialog", { name: "Delete deploys?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog.getByRole("button", { name: "Delete" })).toBeDisabled();
  await dialog.getByLabel("Type deploys to delete it").fill("deploys");
  await dialog.getByRole("button", { name: "Delete" }).click();
  await expect(page.getByRole("status").getByText("Deleted deploys.")).toBeVisible();
  expect(sentTo(stubs, "DELETE", path)[0]?.request.headers()["if-match"]).toBe('"3"');
});

const DELIVERIES = {
  items: [
    { event_id: "evt_2", attempt: 2, status: 204, duration_ms: 85, at: "2026-11-20T09:05:00Z" },
    { event_id: "evt_2", attempt: 1, status: null, duration_ms: 10000, at: "2026-11-20T09:00:00Z" },
    { event_id: "evt_1", attempt: 1, status: 500, duration_ms: 120, at: "2026-11-20T08:00:00Z" },
  ],
};

test("the deliveries show each attempt's answer, and closing them goes back to the menu", async ({ page }) => {
  await open(page, { [`GET ${W}/webhooks/${DEPLOYS.id}/deliveries`]: { json: DELIVERIES } });
  await press(page, "Deliveries", "deploys");
  const panel = page.getByRole("region", { name: "Deliveries to deploys" }).first();
  await expect(panel.getByRole("row", { name: "evt_2" }).nth(0)).toContainText("204");
  await expect(panel.getByRole("row", { name: "evt_2" }).nth(1)).toContainText("No answer");
  await expect(panel.getByRole("row", { name: "evt_1" })).toContainText("500");
  await panel.getByRole("button", { name: "Close" }).click();
  await expect(more(page, "deploys")).toBeFocused();
});

test("the form, the secret and the deliveries fit every screen size, light and dark", async ({ page }) => {
  test.slow();
  await open(page, {
    [`POST ${W}/webhooks`]: { status: 201, json: MADE },
    [`GET ${W}/webhooks/${DEPLOYS.id}/deliveries`]: { json: DELIVERIES },
  });
  await page.getByRole("button", { name: "New webhook" }).click();
  const form = page.getByRole("dialog", { name: "New webhook" });
  await fitsEverywhere(page, form, { modal: true });
  await form.getByRole("button", { name: "Cancel" }).click();
  await expect(page.getByRole("button", { name: "New webhook" })).toBeFocused();
  await make(page);
  await fitsEverywhere(page, page.getByRole("status").filter({ has: page.getByLabel("Signing secret of alerts") }));
  await press(page, "Deliveries", "deploys");
  await fitsEverywhere(page, page.getByRole("region", { name: "Deliveries to deploys" }).first());
});
