// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The workspace's Audit page. A read of other people's records is itself recorded, so most tests here count the
// reads: one when the page opens, one for each press, and none from anything else.
import { expect, test, type Page } from "@playwright/test";
import { AUDIT_FIRST, AUDIT_SECOND, PRIYA } from "./stubs-audit";
import { AUDIT_OVERRIDES, CAPABILITIES, NOW, stubApi, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const LENA = "usr_01jde6x3rgf8xsrbaebxn7q35b";
const WS = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";

async function open(page: Page, search = "", overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, { ...AUDIT_OVERRIDES, ...overrides });
  await page.goto(`/w/acme/audit${search}`);
  await stubs.settled();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Audit");
  const reads = () =>
    stubs.sent.filter((s) => s.path === `${WS}/audit`).map((s) => new URL(s.request.url()).searchParams);
  return { stubs, reads };
}

const table = (page: Page) => page.getByRole("region", { name: "Audit records" });
const rows = (page: Page) => table(page).getByRole("row");
const form = (page: Page) => page.getByRole("search", { name: "Search the audit trail" });
const search = (page: Page) => form(page).getByRole("button", { name: "Search", exact: true });
const refused = (status: number, code: string) => ({
  [`GET ${WS}/audit`]: { status, json: { error: { code, message: "refused", support_id: "stub-1" } } },
});

test("the last day's records, newest first, with who, what and the outcome", async ({ page }) => {
  const { reads } = await open(page);
  await expect(rows(page)).toHaveCount(AUDIT_FIRST.length + 1);
  await expect(rows(page).nth(1)).toContainText("grant.create");
  await expect(rows(page).nth(1)).toContainText("main.ops.readings");
  const denied = rows(page).filter({ hasText: "table.read" });
  await expect(denied).toContainText("Priya Shah");
  await expect(denied).toContainText("through nightly-report");
  await expect(denied).toContainText("Denied");
  await expect(denied).toContainText("12 times");
  await expect(rows(page).filter({ hasText: "session.create" })).toContainText("No signed-in person");
  await expect(rows(page).filter({ hasText: "compute.stop" })).toContainText("The platform");
  expect(reads()).toHaveLength(1);
  expect(Object.fromEntries(reads()[0] ?? [])).toEqual({
    from: "2026-11-27T17:41:00.000Z",
    to: "2026-11-28T17:41:00.000Z",
  });
});

test("nothing but a press reads again: not time, focus or a reconnect, and no event stream is open", async ({
  page,
  context,
}) => {
  await page.clock.install({ time: new Date(NOW) });
  const streams: string[] = [];
  page.on("request", (r) => {
    const path = new URL(r.url()).pathname;
    if (path.endsWith("/events")) streams.push(path);
  });
  const stubs = await stubApi(page, AUDIT_OVERRIDES);
  await page.goto("/w/acme/audit");
  await stubs.settled();
  await expect(rows(page)).toHaveCount(AUDIT_FIRST.length + 1);
  const count = () => stubs.sent.filter((s) => s.path === `${WS}/audit`).length;

  await context.setOffline(true);
  await context.setOffline(false);
  await page.evaluate(() => {
    document.dispatchEvent(new Event("visibilitychange"));
    window.dispatchEvent(new Event("focus"));
  });
  await page.clock.runFor("30:00");
  await stubs.idle();
  expect(count()).toBe(1);
  // An event could read the list again only through the area's stream: the page asks for no topic, so none opens.
  expect(streams).toEqual([]);

  await page.getByRole("button", { name: "Read again" }).click();
  await expect.poll(count).toBe(2);
});

test("Read again reads once for each press, even in the same instant", async ({ page }) => {
  const { stubs, reads } = await open(page);
  await page.getByRole("button", { name: "Read again" }).click();
  await expect.poll(() => reads().length).toBe(2);
  await page.getByRole("button", { name: "Read again" }).click();
  await expect.poll(() => reads().length).toBe(3);
  await stubs.idle();
  expect(reads()).toHaveLength(3);
});

test("a search reads once, its address shows the same search, and Back returns to the one before", async ({ page }) => {
  const { stubs, reads } = await open(page);
  await expect(rows(page).first()).toBeVisible();
  const person = form(page).getByLabel("Person");
  await expect(person.getByRole("option", { name: "Me (Asha Rao)" })).toBeAttached();
  await person.selectOption({ label: "Lena Fischer" });
  await form(page).getByLabel("Action", { exact: true }).fill("table.");
  await form(page).getByLabel("Outcome").selectOption("denied");
  await form(page).getByLabel("Time").selectOption("7d");
  await stubs.idle();
  expect(reads(), "the draft asks nothing").toHaveLength(1);

  await search(page).click();
  await expect(page).toHaveURL(`/w/acme/audit?principal=${LENA}&action=table.&outcome=denied&time=7d`);
  await expect(rows(page).first()).toBeVisible();
  await stubs.idle();
  expect(reads()).toHaveLength(2);
  expect(Object.fromEntries(reads()[1] ?? [])).toEqual({
    principal: LENA,
    action: "table.",
    outcome: "denied",
    from: "2026-11-21T17:41:00.000Z",
    to: "2026-11-28T17:41:00.000Z",
  });

  await page.goBack();
  await expect(page).toHaveURL("/w/acme/audit");
  await expect(person).toHaveValue("");
  await expect(form(page).getByLabel("Time")).toHaveValue("24h");
});

test("Show more asks for the next page of the same search", async ({ page }) => {
  const { stubs, reads } = await open(page);
  await expect(page.getByText("6 rows shown", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Show more" }).click();
  await expect(rows(page)).toHaveCount(AUDIT_FIRST.length + AUDIT_SECOND.length + 1);
  await expect(page.getByRole("button", { name: "Show more" })).toHaveCount(0);
  await stubs.idle();
  expect(reads()).toHaveLength(2);
  const [first, second] = reads().map((r) => Object.fromEntries(r));
  expect(second).toEqual({ ...first, page_token: "more" });
});

test("a person's name leads to their access, in the table and in a record", async ({ page }) => {
  await open(page);
  const href = `/w/acme/access/${PRIYA.id}`;
  const denied = rows(page).filter({ hasText: "table.read" });
  await expect(denied.getByRole("link", { name: "Priya Shah" })).toHaveAttribute("href", href);
  await denied.getByRole("link", { name: /^Open the record table\.read/ }).click();
  const dialog = page.getByRole("dialog", { name: "table.read" });
  await expect(dialog.getByRole("link", { name: "Priya Shah" })).toHaveAttribute("href", href);
});

test("without the Access page a person's name is no link", async ({ page }) => {
  const pages = [...CAPABILITIES.pages.filter((p) => p !== "access"), "audit"];
  const { stubs } = await open(page, "", { [`GET ${WS}/me/capabilities`]: { json: { ...CAPABILITIES, pages } } });
  await stubs.idle();
  const denied = rows(page).filter({ hasText: "table.read" });
  await expect(denied).toContainText("Priya Shah");
  await expect(denied.getByRole("link", { name: "Priya Shah" })).toHaveCount(0);
});

test("one record: its facts, how it was decided, and its object's history", async ({ page }) => {
  const { stubs, reads } = await open(page);
  await table(page)
    .getByRole("link", { name: /^Open the record table\.read/ })
    .click();
  const dialog = page.getByRole("dialog", { name: "table.read" });
  await fitsEverywhere(page, dialog, { modal: true });
  for (const text of [`Priya Shah · ${PRIYA.id}`, "SELECT", "NO_GRANT", "192.0.2.20", "q_01jf0salaries", "sup_7f3k2"])
    await expect(dialog).toContainText(text);
  await expect(dialog.getByRole("heading", { name: "How it was decided" })).toBeVisible();
  await expect(dialog.getByRole("heading", { name: "Details" })).toHaveCount(0);
  await stubs.idle();
  expect(reads(), "the row already holds the record").toHaveLength(1);

  await dialog.getByRole("button", { name: "This object's history" }).click();
  await expect(dialog).toBeHidden();
  await expect(page).toHaveURL("/w/acme/audit?object_kind=table&object_id=tbl_01jf0salaries&time=30d");
  await expect(rows(page)).toHaveCount(2);
  await expect(form(page).getByLabel("Object id")).toHaveValue("tbl_01jf0salaries");
  await stubs.idle();
  expect(reads()).toHaveLength(2);
});

test("a changed secret says only that it changed, and what the server withholds is left out", async ({ page }) => {
  await open(page);
  await table(page)
    .getByRole("link", { name: /^Open the record secret\.update/ })
    .click();
  const dialog = page.getByRole("dialog", { name: "secret.update" });
  await expect(dialog.getByText("Changed (secret, not recorded)")).toHaveCount(2);
  await expect(dialog.getByRole("heading", { name: "How it was decided" })).toHaveCount(0);
  await expect(dialog.getByText("Address", { exact: true })).toHaveCount(0);
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
});

test("the open record is in the address: Back closes it, a reload opens it again, and neither adds a read", async ({
  page,
}) => {
  const { stubs, reads } = await open(page, "?time=7d");
  const link = table(page).getByRole("link", { name: /^Open the record secret\.update/ });
  const dialog = page.getByRole("dialog", { name: "secret.update" });
  await link.click();
  await expect(dialog).toBeVisible();
  await expect(page).toHaveURL(`/w/acme/audit?time=7d&record=${AUDIT_FIRST[2]!.id}`);
  await page.goBack();
  await expect(dialog).toBeHidden();
  await expect(page).toHaveURL("/w/acme/audit?time=7d");
  await page.goForward();
  await expect(dialog).toBeVisible();
  await dialog.getByRole("button", { name: "Close" }).click();
  await expect(dialog).toBeHidden();
  await expect(page).toHaveURL("/w/acme/audit?time=7d");
  await expect(link).toBeFocused();
  await stubs.idle();
  expect(reads()).toHaveLength(1);

  await link.click();
  await page.reload();
  await expect(dialog).toBeVisible();
  await stubs.idle();
  expect(reads(), "the reload reads the list, and the row holds the record").toHaveLength(2);
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  await expect(page).toHaveURL("/w/acme/audit?time=7d");
});

test("a record from a link that is not in the rows is read once", async ({ page }) => {
  const id = AUDIT_SECOND[0]!.id;
  const { stubs, reads } = await open(page, `?record=${id}`);
  const one = () => stubs.sent.filter((s) => s.path === `${WS}/audit/${id}`).length;
  const dialog = page.getByRole("dialog", { name: "workspace.update" });
  await expect(dialog).toContainText("acme-dev");
  await dialog.getByRole("button", { name: "Close" }).click();
  await expect(dialog).toBeHidden();
  await expect(page).toHaveURL("/w/acme/audit");
  await stubs.idle();
  expect([one(), reads().length]).toEqual([1, 1]);
});

test("a record that is not there leaves the list as it is and says so", async ({ page }) => {
  const gone = "aud_01jf0a0000000000000000000z";
  await open(page, `?record=${gone}`, {
    [`GET ${WS}/audit/${gone}`]: {
      status: 404,
      json: { error: { code: "not_found", message: "no record", support_id: "stub-1" } },
    },
  });
  await expect(page.getByText("This record is not here, or you may not see it.")).toBeVisible();
  await expect(rows(page)).toHaveCount(AUDIT_FIRST.length + 1);
  await expect(page.getByRole("dialog")).toHaveCount(0);
});

test("a role set on a team names the team, in the list and in the record", async ({ page }) => {
  const team = "team_01jde6x3rgf8xsrbaebxn7q36c";
  const entry = { ...AUDIT_FIRST[0]!, action: "role_binding.set", object: { kind: "principal", id: team } };
  await open(page, "", { [`GET ${WS}/audit`]: { json: { items: [entry] } } });
  const row = rows(page).filter({ hasText: "role_binding.set" });
  await expect(row).toContainText("analytics");
  await expect(row).not.toContainText(team);
  await row.getByRole("link", { name: /^Open the record role_binding\.set/ }).click();
  await expect(page.getByRole("dialog", { name: "role_binding.set" })).toContainText(`principal · analytics · ${team}`);
});

test("what the page is about is said on a press", async ({ page }) => {
  await open(page);
  const help = page.getByText("Reading another person's records is itself recorded.");
  await expect(help).toBeHidden();
  await page.getByRole("button", { name: "Help: Audit" }).click();
  await expect(help).toBeVisible();
});

test("on a phone each record is a short row, and nothing scrolls sideways", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 800 });
  await open(page);
  await expect(rows(page).nth(1)).toBeVisible();
  const box = (await rows(page).nth(1).boundingBox())!;
  expect(box.height).toBeLessThanOrEqual(80);
  // The row names the person as text; the opened record has the link.
  const denied = rows(page).filter({ hasText: "table.read" });
  await expect(denied).toContainText("Priya Shah");
  await expect(denied.getByRole("link", { name: "Priya Shah" })).toHaveCount(0);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(360);
});

test("dates are checked before the server is asked", async ({ page }) => {
  const { stubs, reads } = await open(page);
  await form(page).getByLabel("Time").selectOption("dates");
  await search(page).click();
  await expect(page.getByText("Give both dates.")).toBeVisible();
  await form(page).getByLabel("From", { exact: true }).fill("2026-11-20");
  await form(page).getByLabel("To (included)").fill("2026-11-10");
  await expect(page.getByText("The first date must not be after the last one, or in the future.")).toBeVisible();
  await form(page).getByLabel("From", { exact: true }).fill("2026-09-01");
  await expect(page.getByText("Give at most 31 days.")).toBeVisible();
  await stubs.idle();
  expect(reads()).toHaveLength(1);
  await form(page).getByLabel("From", { exact: true }).fill("2026-11-01");
  await search(page).click();
  await expect(page).toHaveURL("/w/acme/audit?time=dates&from=2026-11-01&to=2026-11-10");
  await expect.poll(() => reads().length).toBe(2);
});

test("Clear filters reads only when the records are of another search", async ({ page }) => {
  const { stubs, reads } = await open(page);
  await form(page).getByLabel("Action", { exact: true }).fill("grant.create");
  await form(page).getByRole("button", { name: "Clear filters" }).click();
  await expect(form(page).getByLabel("Action", { exact: true })).toHaveValue("");
  await stubs.idle();
  expect(reads()).toHaveLength(1);
});

test("a member who asks for another person's records is told why, once", async ({ page }) => {
  const { stubs, reads } = await open(page, `?principal=${PRIYA.id}`, refused(403, "forbidden"));
  await expect(page.getByText("You can search only your own records")).toBeVisible();
  await stubs.idle();
  expect(reads(), "a refusal is not retried").toHaveLength(1);
});

test("a search the server refuses says so and is not retried", async ({ page }) => {
  const { stubs, reads } = await open(page, "?action=nothing.", refused(400, "invalid_request"));
  await expect(page.getByText("The server did not accept this search")).toBeVisible();
  await stubs.idle();
  expect(reads()).toHaveLength(1);
});

test("no record in this time", async ({ page }) => {
  await open(page, "", { [`GET ${WS}/audit`]: { json: { items: [], next_page_token: null } } });
  await expect(page.getByText("No records")).toBeVisible();
  await expect(page.getByRole("button", { name: "Read again" })).toBeVisible();
});

const SIZES = [
  [360, 800],
  [390, 844],
  [768, 1024],
  [1024, 768],
  [1280, 800],
  [1440, 900],
  [1920, 1080],
  [2560, 1440],
  [3440, 1440],
  [3840, 1600],
  [5120, 1440],
] as const;
for (const theme of ["light", "dark"] as const)
  test(`the open record fits every screen, ${theme}`, async ({ page }) => {
    await page.emulateMedia({ colorScheme: theme, reducedMotion: "reduce" });
    await open(page);
    await table(page)
      .getByRole("link", { name: /^Open the record grant\.create/ })
      .click();
    const dialog = page.getByRole("dialog");
    for (const [width, height] of SIZES) {
      await page.setViewportSize({ width, height });
      await expect(async () => {
        const box = (await dialog.boundingBox())!;
        const size = `${width}x${height}`;
        expect(box.x, size).toBeGreaterThanOrEqual(0);
        expect(box.y, size).toBeGreaterThanOrEqual(0);
        expect(box.x + box.width, size).toBeLessThanOrEqual(width);
        expect(box.y + box.height, size).toBeLessThanOrEqual(height);
        const over = await dialog.evaluate((el) =>
          [el, ...el.querySelectorAll("*")]
            .filter((e) => e.scrollWidth > e.clientWidth + 1 && getComputedStyle(e).overflowX !== "visible")
            .map((e) => `${e.tagName}.${e.className}`),
        );
        expect(over, size).toEqual([]);
      }).toPass({ timeout: 5_000 });
    }
  });
