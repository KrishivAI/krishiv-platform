// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A table's Lineage tab (LI-2a) and what a change of it would affect (LI-2b): the graph and its table, one step more,
// self edges and copies, a path through objects the reader cannot see, the views that use it, and Rename and Drop with
// the views that fail and their refusals.
import { expect, type Page, test } from "@playwright/test";
import { LINEAGE_SERVED } from "../src/lib/catalog/served";
import { DROPPED_PAGE, NOW, OBJECT_ORDER, type Overrides, stubApi } from "./stubs";
import { fromMenu } from "./catalog-page";
import {
  API,
  BRANCHED,
  GRAPH,
  IMPACT,
  LINEAGE_PATH,
  lineagePage,
  NARROW,
  NO_USE,
  NOTHING,
  STEP,
  USED_BY,
  WITH_COPIES,
} from "./stubs-lineage";

test.skip(!LINEAGE_SERVED, "the lineage routes are not served yet");

async function open(page: Page, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, { ...lineagePage(), ...overrides });
  await page.goto(LINEAGE_PATH);
  await stubs.settled();
  return stubs;
}
/** Opens one of the two parts that are closed at first. */
const openPart = (page: Page, name: "Whole picture" | "Check a change") =>
  page.locator("summary", { hasText: name }).click();
async function openWhole(page: Page, overrides: Overrides = {}) {
  const stubs = await open(page, overrides);
  await openPart(page, "Whole picture");
  return stubs;
}
const connections = (page: Page) => page.locator(".l-rows").getByRole("row");
const graph = (page: Page) => page.getByRole("group", { name: "Lineage of main.sales.order" });
const uses = (page: Page) => page.getByRole("region", { name: "Used by" });
const ONLY_VIEWS =
  "Only views that you can see are looked up. Queries, dashboards, jobs and programs can use this table too.";
const refusal = (status: number, title: string) => ({ status, json: { type: "about:blank", title, status } });

test("the graph shows what the table reads and feeds, and the table under it says the same", async ({ page }) => {
  const stubs = await openWhole(page);
  await expect(graph(page).getByRole("link", { name: "raw_orders" })).toHaveAttribute(
    "href",
    "/w/acme/catalog/main/raw/raw_orders",
  );
  await expect(graph(page)).toContainText("This object");
  await expect(graph(page).getByText("Dropped")).toBeVisible();
  // A dropped view has no page.
  await expect(graph(page).getByRole("link", { name: "v_old" })).toHaveCount(0);
  await expect(page.getByText(/Recorded: notebooks and SQL since .*2026/)).toContainText("Not recorded: pipelines");

  const through = "Through objects you cannot see";
  await expect(connections(page).filter({ hasText: "raw_orders" })).not.toContainText(through);
  await expect(connections(page).filter({ hasText: "main.landing.files" })).toContainText(through);
  const asked = stubs.sent.filter((s) => s.path === `${API}/lineage/graph`).map((s) => new URL(s.request.url()));
  expect(asked.map((u) => u.search)).toEqual(["?node=table%3Atbl_order&direction=both&depth=3&copies=false"]);
});

test("self edges and copies are hidden until they are asked for", async ({ page }) => {
  const stubs = await openWhole(page, { [`GET ${API}/lineage/graph`]: [{ json: GRAPH }, { json: WITH_COPIES }] });
  await expect(graph(page).getByText("order_backup")).toHaveCount(0);
  const copies = page.getByRole("checkbox", { name: "Show copies" });
  await copies.focus();
  await page.keyboard.press("Space");
  await expect(graph(page).getByText("order_backup", { exact: true })).toBeVisible();
  await expect(copies).toBeFocused();
  const last = stubs.sent.filter((s) => s.path === `${API}/lineage/graph`).at(-1);
  expect(new URL(last?.request.url() ?? "").searchParams.get("copies")).toBe("true");
  await expect(page.getByRole("img", { name: "Reads and writes itself" })).toHaveCount(0);
  await page.getByRole("checkbox", { name: "Show self edges" }).check();
  await expect(page.getByRole("img", { name: "Reads and writes itself" })).toBeVisible();
});

test("copies that cannot be read leave a way back", async ({ page }) => {
  await openWhole(page, { [`GET ${API}/lineage/graph`]: [{ json: GRAPH }, refusal(503, "Unavailable")] });
  await page.getByRole("checkbox", { name: "Show copies" }).check();
  await expect(page.getByRole("button", { name: "Try again" })).toBeVisible();
  await page.getByRole("checkbox", { name: "Show copies" }).uncheck();
  await expect(graph(page).getByRole("link", { name: "raw_orders" })).toBeVisible();
});

test("one step more is read from the object at the edge", async ({ page }) => {
  const stubs = await openWhole(page, { [`GET ${API}/lineage/graph`]: [{ json: GRAPH }, { json: STEP }] });
  await expect(graph(page).getByText("board_report")).toHaveCount(0);
  await page.getByRole("button", { name: "Show more connected to main.sales.top_customers" }).click();
  await expect(graph(page).getByRole("link", { name: "board_report" })).toBeVisible();
  // The button is gone, and the focus stays with its card.
  await expect(page.getByRole("button", { name: "Connections of main.sales.top_customers" })).toBeFocused();
  const last = stubs.sent.filter((s) => s.path === `${API}/lineage/graph`).at(-1);
  expect(new URL(last?.request.url() ?? "").search).toBe("?node=table%3Atbl_top&direction=down&depth=1&copies=false");
});

test("a step that cannot be read is said, and can be tried again", async ({ page }) => {
  await openWhole(page, {
    [`GET ${API}/lineage/graph`]: [{ json: GRAPH }, refusal(503, "Unavailable"), { json: STEP }],
  });
  await page.getByRole("button", { name: "Show more connected to main.sales.top_customers" }).click();
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(graph(page).getByRole("link", { name: "board_report" })).toBeVisible();
});

test("a step belongs to the answer it was opened on", async ({ page }) => {
  await openWhole(page, { [`GET ${API}/lineage/graph`]: [{ json: GRAPH }, { json: STEP }, { json: GRAPH }] });
  await page.getByRole("button", { name: "Show more connected to main.sales.top_customers" }).click();
  await expect(graph(page).getByRole("link", { name: "board_report" })).toBeVisible();
  // Leaving the tab for longer than an answer is kept fresh reads the graph again on the way back.
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange", { bubbles: true })));
  await expect(graph(page).getByText("board_report")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Show more connected to main.sales.top_customers" })).toBeVisible();
});

test("a phone has the table, with the steps on from it", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 740 });
  await openWhole(page, { [`GET ${API}/lineage/graph`]: [{ json: GRAPH }, { json: STEP }] });
  await expect(graph(page)).toBeHidden();
  await page.getByRole("button", { name: "Show more connected to main.sales.top_customers" }).click();
  await expect(connections(page).filter({ hasText: "board_report" })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Connections" })).toBeFocused();
});

test("a reader who may not see every object learns that a path is hidden, and not how much", async ({ page }) => {
  await openWhole(page, lineagePage(NARROW));
  const hidden = connections(page).filter({ hasText: "daily_returns" });
  await expect(hidden).toContainText("Through objects you cannot see");
  await expect(page.locator(".l-view")).not.toContainText(/\d+ (hidden|objects you cannot see)/);
  await expect(graph(page).getByText("raw_orders")).toHaveCount(0);
});

test("a branch is told apart from its main line, and does not lead to the main line's page", async ({ page }) => {
  await openWhole(page, lineagePage(BRANCHED));
  await expect(graph(page).getByText("daily_revenue", { exact: true })).toHaveCount(2);
  await expect(graph(page).getByRole("link", { name: "daily_revenue" })).toHaveCount(1);
  const main = graph(page).getByRole("button", { name: "Connections of main.sales.daily_revenue", exact: true });
  await expect(main).toHaveCount(1);
  const name = "Connections of main.sales.daily_revenue (Branch br_featu)";
  await graph(page).getByRole("button", { name, exact: true }).click();
  await expect(page.getByRole("heading", { name, exact: true })).toBeVisible();
});

test("the connections of one object can be shown alone", async ({ page }) => {
  await openWhole(page);
  const pick = graph(page).getByRole("button", { name: "Connections of main.sales.daily_revenue" });
  await pick.click();
  await expect(pick).toHaveAttribute("aria-pressed", "true");
  await expect(page.locator(".l-rows tbody tr")).toHaveCount(2);
  await page.getByRole("button", { name: "Show all connections" }).click();
  await expect(connections(page).filter({ hasText: "raw_orders" })).toBeVisible();
});

test("an object without recorded lineage does not claim that nothing depends on it", async ({ page }) => {
  await openWhole(page, lineagePage(NOTHING));
  await expect(page.getByText("That does not mean nothing depends on it.")).toBeVisible();
  await expect(graph(page)).toHaveCount(0);
});

test("a change is checked before it is made, and hidden effects are always named", async ({ page }) => {
  const stubs = await open(page);
  await openPart(page, "Check a change");
  await page.getByLabel("Change", { exact: true }).selectOption({ label: "Drop a column" });
  await page.getByLabel("Column", { exact: true }).selectOption("amount");
  await expect(page.getByText("Lineage is recorded for whole objects, not for columns.")).toBeVisible();
  const answer = page.getByRole("status").filter({ hasText: "This affects" });
  await expect(answer).toContainText("This affects 3 objects:");
  await expect(answer).toContainText("main.sales.v_revenue");
  await expect(answer).toContainText("There may be effects on objects you cannot see.");
  const asked = stubs.sent
    .filter((s) => s.path === `${API}/lineage/impact`)
    .map((s) => new URL(s.request.url()).search);
  expect(asked).toEqual(["?node=table%3Atbl_order&change=drop_column&column=amount"]);
});

test("a list that is cut says there are more, and counts what it shows", async ({ page }) => {
  await open(page, lineagePage(GRAPH, { ...IMPACT, truncated: true }));
  await openPart(page, "Check a change");
  await page.getByLabel("Change", { exact: true }).selectOption({ label: "Drop it" });
  const answer = page.getByRole("status").filter({ hasText: "This affects 3 objects:" });
  await expect(answer.locator("dd li")).toHaveCount(3);
  await expect(answer).toContainText("There are more than the list holds.");
});

test("a cut answer without a visible object does not say that nothing depends on it", async ({ page }) => {
  await open(page, lineagePage(GRAPH, { ...IMPACT, groups: [], truncated: true }));
  await openPart(page, "Check a change");
  await page.getByLabel("Change", { exact: true }).selectOption("rename");
  await expect(page.getByText("There is more lineage than could be read")).toBeVisible();
  await expect(page.getByText("No dependent object is recorded.")).toHaveCount(0);
  await expect(page.getByText("There may be effects on objects you cannot see.")).toBeVisible();
});

test("effects the reader may not ask for are said to be unread, not absent", async ({ page }) => {
  await open(page, { [`GET ${API}/lineage/impact`]: refusal(403, "Forbidden") });
  await openPart(page, "Check a change");
  await page.getByLabel("Change", { exact: true }).selectOption({ label: "Drop it" });
  await expect(page.getByText("What this affects could not be read. You can go on without it.")).toBeVisible();
  await expect(page.getByText("No dependent object is recorded.")).toHaveCount(0);
});

test("a table is dropped with the version that was shown", async ({ page }) => {
  const stubs = await open(page, {
    ...DROPPED_PAGE,
    [`DELETE ${API}/objects/tbl_order`]: {
      json: { id: "tbl_order", kind: "table", full_name: "main.sales.order", in_trash: true },
    },
  });
  await fromMenu(page, "Drop");
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("You can bring it back until December 5, with its rows and who can use it.");
  await expect(dialog).toContainText("Without it these views fail, and so do views built on them:");
  await expect(dialog.getByRole("listitem")).toHaveText([
    /finance\.v_board\s*View/,
    /finance\.weekly_orders\s*Materialized view/,
  ]);
  await expect(dialog).toContainText(ONLY_VIEWS);
  await dialog.getByRole("button", { name: "Drop", exact: true }).click();
  await expect(page.getByText("main.sales.order was dropped")).toBeVisible();
  await expect(page.getByRole("link", { name: "Open Recently deleted" })).toBeVisible();
  await expect(page.getByRole("status").filter({ hasText: "was dropped" })).toBeFocused();
  const drop = stubs.sent.find((s) => s.method === "DELETE");
  expect(drop?.request.headers()["if-match"]).toBe('"1"');
  // Nothing asks for the object or its name again, which would answer "not found" over what is said here.
  await stubs.settled();
  const after = stubs.sent.slice(stubs.sent.findIndex((s) => s.method === "DELETE") + 1).map((s) => s.path);
  expect(after.filter((p) => p.endsWith("/lookup") || p.endsWith("/objects/tbl_order"))).toEqual([]);
});

test("a drop still goes ahead when its effects cannot be read, and a changed object is said", async ({ page }) => {
  await open(page, {
    [`GET ${API}/lineage/used-by`]: refusal(400, "Bad request"),
    [`GET ${API}/dropped`]: refusal(400, "Bad request"),
    [`DELETE ${API}/objects/tbl_order`]: refusal(412, "The object changed"),
  });
  await fromMenu(page, "Drop");
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("The views that use it could not be read. You can go on without them.");
  await expect(dialog).toContainText("You can bring it back from Recently deleted, which says until when.");
  await dialog.getByRole("button", { name: "Drop", exact: true }).click();
  await expect(dialog).toContainText("The object changed since you opened it.");
});

test("a window without a view that fails says only that none was seen", async ({ page }) => {
  await open(page, lineagePage(GRAPH, IMPACT, NO_USE));
  await fromMenu(page, "Drop");
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("No view that you can see uses it");
  await expect(dialog).toContainText("finance.v_broken and 2 more could not be read and may use this table too.");
  await expect(dialog).not.toContainText("these views fail");
});

test("an external table is said to be gone for good", async ({ page }) => {
  const stubs = await open(page, {
    [`GET ${API}/objects/tbl_order`]: { json: { ...OBJECT_ORDER, details: { managed: false } } },
  });
  await fromMenu(page, "Drop");
  await expect(page.getByRole("dialog")).toContainText("It cannot be brought back.");
  await stubs.settled();
  expect(stubs.sent.filter((s) => s.path === `${API}/dropped`)).toHaveLength(0);
});

test("a window asks for the views again and does not show the list of an earlier look", async ({ page }) => {
  const [board] = USED_BY.items;
  await open(page, {
    [`GET ${API}/lineage/used-by`]: [
      { json: { ...USED_BY, items: [board] } },
      refusal(400, "Bad request"),
      { json: USED_BY },
    ],
  });
  await expect(uses(page).getByRole("listitem")).toHaveCount(1);
  await fromMenu(page, "Rename");
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("The views that use it could not be read.");
  await expect(dialog.getByRole("listitem")).toHaveCount(0);
  await dialog.getByRole("button", { name: "Try again" }).click();
  await expect(dialog.getByRole("listitem")).toHaveCount(2);
});

test("a table is renamed, and its page moves to the new name", async ({ page }) => {
  const renamed = { ...OBJECT_ORDER, name: "orders", full_name: "main.sales.orders", version: 2 };
  const stubs = await open(page, {
    [`POST ${API}/objects/tbl_order:rename`]: [refusal(409, "Name taken"), { json: renamed }],
  });
  await fromMenu(page, "Rename");
  const dialog = page.getByRole("dialog");
  const go = dialog.getByRole("button", { name: "Rename", exact: true });
  await expect(go).toBeDisabled();
  await expect(dialog).toContainText("These views use the old name and fail until you change them:");
  await expect(dialog.getByRole("listitem")).toHaveCount(2);
  await dialog.getByLabel("New name").fill("orders");
  await go.click();
  await expect(dialog).toContainText("This schema already has an object with that name.");
  await go.click();
  await expect(page).toHaveURL(/\/catalog\/main\/sales\/orders/);
  expect(stubs.sent.find((s) => s.method === "POST" && s.path.endsWith(":rename"))?.request.postDataJSON()).toEqual({
    name: "orders",
  });
});

test("what uses the table is listed from the definitions, with a link to each", async ({ page }) => {
  const stubs = await open(page);
  await expect(uses(page).getByRole("link", { name: "finance.v_board" })).toHaveAttribute(
    "href",
    "/w/acme/catalog/main/finance/v_board",
  );
  await expect(uses(page).getByRole("listitem").filter({ hasText: "weekly_orders" })).toContainText(
    "Materialized view",
  );
  await expect(uses(page)).toContainText(ONLY_VIEWS);
  const asked = stubs.sent.filter((s) => s.path === `${API}/lineage/used-by`).map((s) => new URL(s.request.url()));
  expect(asked.map((u) => u.searchParams.get("node"))).toEqual(["table:tbl_order"]);
});

test("the tab opens on two lists: what the table comes from, one step back, and the views that use it", async ({
  page,
}) => {
  await open(page);
  await expect(graph(page)).toBeHidden();
  // What is recorded explains the picture, not the list of views.
  await expect(page.getByText("Recorded: notebooks")).toBeHidden();
  const from = page.getByRole("region", { name: "Comes from" }).getByRole("listitem");
  await expect(from).toHaveCount(2);
  await expect(from.first().getByRole("link", { name: "raw.raw_orders" })).toHaveAttribute(
    "href",
    "/w/acme/catalog/main/raw/raw_orders",
  );
  await expect(from.nth(1)).toContainText("landing.files");
  await expect(from.nth(1)).toContainText("Volume, ");
  // Only views: what was seen to be made from it is in the whole picture.
  await expect(uses(page).getByRole("listitem")).toHaveCount(2);
  await openPart(page, "Whole picture");
  await expect(graph(page).getByRole("link", { name: "daily_revenue" })).toBeVisible();
});

test("no view found says what was not looked up, and names the views that could not be read", async ({ page }) => {
  await open(page, lineagePage(NOTHING, IMPACT, NO_USE));
  await expect(uses(page)).toContainText("No view that you can see uses it");
  await expect(uses(page)).toContainText("finance.v_broken and 2 more could not be read and may use this table too.");
  await expect(uses(page)).toContainText(ONLY_VIEWS);
});

test("a second page of uses is read on request, and the first stays when it fails", async ({ page }) => {
  const [first, second] = USED_BY.items;
  const stubs = await open(page, {
    [`GET ${API}/lineage/used-by`]: [
      { json: { ...USED_BY, items: [first], next_page_token: "page2" } },
      refusal(503, "Unavailable"),
      { json: { ...USED_BY, items: [second] } },
    ],
  });
  await uses(page).getByRole("button", { name: "Show more" }).click();
  await expect(uses(page).getByRole("link", { name: "finance.v_board" })).toBeVisible();
  await uses(page).getByRole("button", { name: "Try again" }).click();
  await expect(uses(page).getByRole("link", { name: "finance.weekly_orders" })).toBeVisible();
  await expect(uses(page).getByRole("link", { name: "finance.v_board" })).toBeVisible();
  await expect(uses(page).getByRole("button", { name: "Show more" })).toHaveCount(0);
  const last = stubs.sent.filter((s) => s.path === `${API}/lineage/used-by`).at(-1);
  expect(new URL(last?.request.url() ?? "").searchParams.get("page_token")).toBe("page2");
});

test("uses that cannot be read are said, and the graph stays", async ({ page }) => {
  await openWhole(page, { [`GET ${API}/lineage/used-by`]: [refusal(503, "Unavailable"), { json: USED_BY }] });
  await expect(graph(page).getByRole("link", { name: "raw_orders" })).toBeVisible();
  await expect(uses(page).getByRole("alert")).toContainText("This could not be read");
  await expect(uses(page).getByRole("alert")).toContainText("The table itself is fine.");
  await expect(uses(page)).not.toContainText("Only views");
  await uses(page).getByRole("button", { name: "Try again" }).click();
  await expect(uses(page).getByRole("link", { name: "finance.v_board" })).toBeVisible();
});
