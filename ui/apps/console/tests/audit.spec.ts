// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The workspace's Audit log. A read of other people's records is itself recorded, so most tests here count the
// reads: one when the page opens, one for each press, and none from anything else.
import { readFile } from "node:fs/promises";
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
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Audit log");
  const reads = () =>
    stubs.sent.filter((s) => s.path === `${WS}/audit`).map((s) => new URL(s.request.url()).searchParams);
  return { stubs, reads };
}

const rows = (page: Page) => page.locator(".au-list li");
const row = (page: Page, name: string) => rows(page).getByRole("link", { name });
const find = (page: Page) => page.getByRole("combobox", { name: "Find a person, table or change" });
const offered = (page: Page) => page.getByRole("listbox").getByRole("option");
const time = (page: Page) => page.getByRole("combobox", { name: "Time", exact: true });
const panel = (page: Page, name: string) => page.getByRole("complementary", { name });
const REFUSED = "Priya Shah was refused main.hr.salaries";
const SECRET = "Asha Rao changed the secret warehouse-password";
/** Types in the find box and takes one of what it offers. */
async function pick(page: Page, text: string, option: string) {
  await find(page).fill(text);
  await page.getByRole("option", { name: option }).click();
}
const refused = (status: number, code: string) => ({
  [`GET ${WS}/audit`]: { status, json: { error: { code, message: "refused", support_id: "stub-1" } } },
});

test("the last week's records, newest first, a sentence each, and only what went wrong stands out", async ({
  page,
}) => {
  const { reads } = await open(page);
  await expect(rows(page)).toHaveCount(AUDIT_FIRST.length);
  await expect(page.getByRole("heading", { level: 2, name: "Today" })).toBeVisible();
  await expect(rows(page).nth(0)).toContainText("Asha Rao gave data-eng access");
  await expect(rows(page).nth(0)).toContainText("Read main.ops.readings");
  await expect(rows(page).nth(1)).toContainText(REFUSED);
  await expect(rows(page).nth(1)).toContainText("No access, through nightly-report, 12 times");
  await expect(rows(page).nth(4)).toContainText("Someone could not sign in");
  await expect(rows(page).nth(5)).toContainText("Krishiv stopped the compute etl-m");
  await expect(page.locator(".au-list .ic.warn")).toHaveCount(3);
  expect(reads()).toHaveLength(1);
  expect(Object.fromEntries(reads()[0] ?? [])).toEqual({
    from: "2026-11-21T17:41:00.000Z",
    to: "2026-11-28T17:41:00.000Z",
  });
});

test("the records are under their days", async ({ page }) => {
  const on = (at: string, id: string) => ({ ...AUDIT_FIRST[0]!, at, id });
  const items = [
    on("2026-11-28T00:01:00Z", "aud_a"),
    on("2026-11-27T23:59:00Z", "aud_b"),
    on("2026-11-25T09:00:00Z", "aud_c"),
  ];
  await open(page, "", { [`GET ${WS}/audit`]: { json: { items } } });
  await expect(page.locator(".au-list h2")).toHaveText(["Today", "Yesterday", "November 25"]);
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
  await expect(rows(page)).toHaveCount(AUDIT_FIRST.length);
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

test("each choice reads once and is in the address, a press takes it away, and Back returns to the one before", async ({
  page,
}) => {
  const { stubs, reads } = await open(page);
  await expect(rows(page).first()).toBeVisible();
  await find(page).click();
  await expect(offered(page)).toHaveText(["Refused", "Failed", "Asha Rao (you)"]);
  await find(page).fill("lena");
  await stubs.idle();
  expect(reads(), "typing asks for no records").toHaveLength(1);
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(`/w/acme/audit?principal=${LENA}`);
  await expect(find(page)).toHaveValue("");
  await pick(page, "refused", "Refused");
  await time(page).selectOption("30d");
  await expect(page).toHaveURL(`/w/acme/audit?principal=${LENA}&outcome=denied&time=30d`);
  await expect.poll(() => reads().length).toBe(4);
  expect(Object.fromEntries(reads()[3] ?? [])).toEqual({
    principal: LENA,
    outcome: "denied",
    from: "2026-10-29T17:41:00.000Z",
    to: "2026-11-28T17:41:00.000Z",
  });

  await page.getByRole("button", { name: "Stop showing only Lena Fischer" }).click();
  await expect(page).toHaveURL("/w/acme/audit?outcome=denied&time=30d");
  await page.goBack();
  await expect(page.getByRole("button", { name: "Stop showing only Lena Fischer" })).toBeVisible();
  await page.goBack();
  await page.goBack();
  await page.goBack();
  await expect(page).toHaveURL("/w/acme/audit");
  await expect(time(page)).toHaveValue("7d");
  await expect(page.getByRole("group", { name: "Shown only" })).toHaveCount(0);
});

test("the arrows walk through what is found, and Escape closes it", async ({ page }) => {
  await open(page);
  await find(page).click();
  const option = (name: string) => page.getByRole("option", { name });
  await expect(option("Refused")).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("ArrowDown");
  await expect(option("Failed")).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("ArrowUp");
  await page.keyboard.press("ArrowUp");
  await expect(option("Asha Rao (you)")).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("Escape");
  await expect(offered(page)).toHaveCount(0);
  await find(page).fill("zzzz");
  await expect(page.getByText("Nothing found")).toBeVisible();
});

test("a table found by its name shows what happened to it, under that name", async ({ page }) => {
  await open(page, "", {
    [`GET ${WS}/search`]: {
      json: {
        items: [{ kind: "table", id: "tbl_01jf0salaries", full_name: "main.hr.salaries" }],
        next_page_token: null,
      },
    },
  });
  await pick(page, "salaries", "main.hr.salaries");
  await expect(page).toHaveURL("/w/acme/audit?object_id=tbl_01jf0salaries");
  await expect(page.getByRole("button", { name: "Stop showing only main.hr.salaries" })).toBeVisible();
  await expect(rows(page)).toHaveCount(1);
});

test("Show more asks for the next page of the same search", async ({ page }) => {
  const { stubs, reads } = await open(page);
  await page.getByRole("button", { name: "Show more" }).click();
  await expect(rows(page)).toHaveCount(AUDIT_FIRST.length + AUDIT_SECOND.length);
  await expect(page.getByRole("button", { name: "Show more" })).toHaveCount(0);
  await stubs.idle();
  expect(reads()).toHaveLength(2);
  const [first, second] = reads().map((r) => Object.fromEntries(r));
  expect(second).toEqual({ ...first, page_token: "more" });
});

test("a person's name leads to their access, and only for a reader who may open it", async ({ page }) => {
  await open(page);
  await row(page, REFUSED).click();
  const access = `/w/acme/access/${PRIYA.id}`;
  await expect(panel(page, "Refused").getByRole("link", { name: "Priya Shah" })).toHaveAttribute("href", access);
  await expect(panel(page, "Refused").getByRole("link", { name: "Give access" })).toHaveAttribute(
    "href",
    `${access}?object=main.hr.salaries`,
  );
});

test("without the Access page nothing leads there", async ({ page }) => {
  const pages = [...CAPABILITIES.pages.filter((p) => p !== "access"), "audit"];
  const { stubs } = await open(page, "", { [`GET ${WS}/me/capabilities`]: { json: { ...CAPABILITIES, pages } } });
  await stubs.idle();
  await row(page, REFUSED).click();
  await expect(panel(page, "Refused")).toContainText("Priya Shah");
  await expect(panel(page, "Refused").getByRole("link")).toHaveCount(0);
});

test("one record at the right: its facts, the rest for support, and everything about its object", async ({ page }) => {
  const { stubs, reads } = await open(page);
  await row(page, REFUSED).click();
  const record = panel(page, "Refused");
  await expect(record.getByText(REFUSED)).toBeFocused();
  for (const text of ["Today at 5:20:44", "Read main.hr.salaries", "Refused: no access", "12 times", "192.0.2.20"])
    await expect(record).toContainText(text);
  await expect(row(page, REFUSED)).toHaveAttribute("aria-current", "true");
  await expect(record.getByText("NO_GRANT")).toBeHidden();
  await record.getByText("Details for support").click();
  for (const text of [PRIYA.id, "SELECT", "NO_GRANT", "q_01jf0salaries", "sup_7f3k2", "How it was decided"])
    await expect(record.getByText(text).first()).toBeVisible();
  await stubs.idle();
  expect(reads(), "the row already holds the record").toHaveLength(1);

  await record.getByRole("button", { name: "All by Priya Shah" }).click();
  await expect(record).toBeHidden();
  await expect(page).toHaveURL(`/w/acme/audit?principal=${PRIYA.id}`);
  await row(page, "Asha Rao gave data-eng access").click();
  await panel(page, "Done").getByRole("button", { name: "All about readings" }).click();
  await expect(page).toHaveURL(`/w/acme/audit?principal=${PRIYA.id}&object_kind=table&object_id=tbl_01jf0readings`);
  await expect(rows(page)).toHaveCount(1);
  await stubs.idle();
  expect(reads()).toHaveLength(3);
});

test("a load that was accepted is only started, and the volume is not offered under the table's name", async ({
  page,
}) => {
  const volume = { kind: "volume", id: "vol_1" };
  const one = { ...AUDIT_FIRST[0]!, action: "table.load", object: volume, changes: [] };
  const items = [
    { ...one, id: "aud_end", outcome: "failed", details: { operation: "op_1", state: "failed" } },
    { ...one, id: "aud_start", details: { mode: "create", target: "main.hr.salaries", state: "accepted" } },
  ];
  await open(page, "", { [`GET ${WS}/audit`]: { json: { items } } });
  await expect(rows(page).nth(0)).toContainText("Asha Rao could not load data from a file");
  await row(page, "Asha Rao started to make the table salaries from a file").click();
  const record = panel(page, "Started");
  await expect(record.getByRole("button", { name: "All by Asha Rao" })).toBeVisible();
  await expect(record.getByRole("button", { name: /^All about/ })).toHaveCount(0);
});

test("a changed secret says only that it changed, and what the server withholds is left out", async ({ page }) => {
  await open(page);
  await row(page, SECRET).click();
  const record = panel(page, "Done");
  await expect(record.getByText("Changed (secret, not recorded)")).toHaveCount(2);
  await record.getByText("Details for support").click();
  await expect(record.getByText("How it was decided")).toHaveCount(0);
  await expect(record.getByText("From", { exact: true })).toHaveCount(0);
  await page.keyboard.press("Escape");
  await expect(record).toBeHidden();
  await expect(row(page, SECRET)).toBeFocused();
});

test("the open record is in the address: Back closes it, a reload opens it again, and neither adds a read", async ({
  page,
}) => {
  const { stubs, reads } = await open(page, "?time=30d");
  const link = row(page, SECRET);
  const dialog = panel(page, "Done");
  await link.click();
  await expect(dialog).toBeVisible();
  await expect(page).toHaveURL(`/w/acme/audit?time=30d&record=${AUDIT_FIRST[2]!.id}`);
  await page.goBack();
  await expect(dialog).toBeHidden();
  await expect(page).toHaveURL("/w/acme/audit?time=30d");
  await page.goForward();
  await expect(dialog).toBeVisible();
  await dialog.getByRole("button", { name: "Close" }).click();
  await expect(dialog).toBeHidden();
  await expect(page).toHaveURL("/w/acme/audit?time=30d");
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
  await expect(page).toHaveURL("/w/acme/audit?time=30d");
});

test("a record from a link that is not in the rows is read once", async ({ page }) => {
  const id = AUDIT_SECOND[0]!.id;
  const { stubs, reads } = await open(page, `?record=${id}`);
  const one = () => stubs.sent.filter((s) => s.path === `${WS}/audit/${id}`).length;
  const dialog = panel(page, "Done");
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
  await expect(rows(page)).toHaveCount(AUDIT_FIRST.length);
  await expect(page.getByRole("complementary")).toHaveCount(0);
});

test("another record takes the place of the open one, and one Back closes it", async ({ page }) => {
  await open(page);
  await row(page, REFUSED).click();
  await row(page, SECRET).click();
  await expect(panel(page, "Done")).toBeVisible();
  await page.goBack();
  await expect(page.getByRole("complementary")).toHaveCount(0);
  await expect(page).toHaveURL("/w/acme/audit");
});

test("a role set on a team names the team, in the list and in the record", async ({ page }) => {
  const team = "team_01jde6x3rgf8xsrbaebxn7q36c";
  const entry = {
    ...AUDIT_FIRST[0]!,
    action: "role_binding.set",
    object: { kind: "principal", id: team },
    details: null,
  };
  await open(page, "", { [`GET ${WS}/audit`]: { json: { items: [entry] } } });
  await row(page, "Asha Rao changed the role of analytics").click();
  const record = panel(page, "Done");
  await record.getByText("Details for support").click();
  await expect(record).toContainText(`principal · analytics · ${team}`);
});

test("what the page is about is said on a press", async ({ page }) => {
  await open(page);
  const help = page.getByText("Reading another person's records is itself recorded.");
  await expect(help).toBeHidden();
  await page.getByRole("button", { name: "Help: Audit log" }).click();
  await expect(help).toBeVisible();
});

test("on a phone the open record takes the page, and its way back is the browser's", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 800 });
  const { stubs, reads } = await open(page);
  await expect(page.getByRole("button", { name: "Download CSV" })).toHaveCount(0);
  await row(page, SECRET).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Done");
  await expect(rows(page)).toHaveCount(0);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(360);
  await page.getByRole("main").getByRole("link", { name: "Audit log" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Audit log");
  await expect(row(page, SECRET)).toBeFocused();
  await expect(page).toHaveURL("/w/acme/audit");
  await page.goForward();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Done");
  await stubs.idle();
  expect(reads()).toHaveLength(1);
});

test("dates are checked before the server is asked", async ({ page }) => {
  const { stubs, reads } = await open(page);
  await time(page).selectOption("dates");
  await expect(page).toHaveURL("/w/acme/audit?time=dates&from=2026-11-22&to=2026-11-28");
  await expect.poll(() => reads().length).toBe(2);
  const [from, to] = [page.getByLabel("From", { exact: true }), page.getByLabel("To (included)")];
  const show = page.getByRole("button", { name: "Show", exact: true });
  await from.fill("");
  await show.click();
  await expect(page.getByText("Give both dates.")).toBeVisible();
  await from.fill("2026-11-20");
  await to.fill("2026-11-10");
  await show.click();
  await expect(page.getByText("The first date must not be after the last one, or in the future.")).toBeVisible();
  await from.fill("2026-09-01");
  await show.click();
  await expect(page.getByText("Give at most 31 days.")).toBeVisible();
  await stubs.idle();
  expect(reads()).toHaveLength(2);
  await from.fill("2026-11-01");
  await show.click();
  await expect(page).toHaveURL("/w/acme/audit?time=dates&from=2026-11-01&to=2026-11-10");
  await expect.poll(() => reads().length).toBe(3);
});

test("the file has every record of the search, not only the rows shown", async ({ page }) => {
  const { reads } = await open(page);
  const file = page.waitForEvent("download");
  await page.getByRole("button", { name: "Download CSV" }).click();
  const download = await file;
  expect(download.suggestedFilename()).toBe("audit-acme-2026-11-21-2026-11-28.csv");
  const text = await readFile(await download.path(), "utf8");
  expect(text.trim().split(/\r?\n/)).toHaveLength(1 + AUDIT_FIRST.length + AUDIT_SECOND.length);
  expect(
    reads()
      .slice(1)
      .map((r) => [r.get("page_size"), r.get("page_token")]),
  ).toEqual([
    ["1000", null],
    ["1000", "more"],
  ]);
  await expect(rows(page)).toHaveCount(AUDIT_FIRST.length);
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

test("nothing found says so, and one press shows everything again", async ({ page }) => {
  await open(page, "?outcome=failed", { [`GET ${WS}/audit`]: { json: { items: [], next_page_token: null } } });
  await expect(page.getByText("Nothing here")).toBeVisible();
  await expect(page.getByRole("button", { name: "Read again" })).toBeVisible();
  await page.getByRole("button", { name: "Show everything" }).click();
  await expect(page).toHaveURL("/w/acme/audit");
  await expect(page.getByRole("button", { name: "Show everything" })).toHaveCount(0);
});

test("the open record fits every screen", async ({ page }) => {
  await open(page);
  await row(page, "Asha Rao gave data-eng access").click();
  await page.getByText("Details for support").click();
  await fitsEverywhere(page, page.locator(".au-record"));
});
