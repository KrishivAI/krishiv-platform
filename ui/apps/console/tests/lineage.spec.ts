// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A table's Lineage tab (LI-2a) and what a change of it would affect (LI-2b): the graph and its table, one step more,
// self edges and copies, a path through objects the reader cannot see, and Rename and Drop with their refusals.
import { expect, type Page, test } from "@playwright/test";
import { LINEAGE_SERVED } from "../src/lib/catalog/served";
import { NOW, OBJECT_ORDER, type Overrides, stubApi } from "./stubs";
import { API, GRAPH, LINEAGE_PATH, lineagePage, NO_IMPACT, NOTHING, STEP } from "./stubs-lineage";

test.skip(!LINEAGE_SERVED, "the lineage routes are not served yet");

async function open(page: Page, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, { ...lineagePage(), ...overrides });
  await page.goto(LINEAGE_PATH);
  await stubs.settled();
  return stubs;
}
const graph = (page: Page) => page.getByRole("group", { name: "Lineage of main.sales.order" });
const refusal = (status: number, title: string) => ({ status, json: { type: "about:blank", title, status } });

test("the graph shows what the table reads and feeds, and the table under it says how", async ({ page }) => {
  const stubs = await open(page);
  await expect(graph(page).getByRole("link", { name: "raw_orders" })).toHaveAttribute(
    "href",
    "/w/acme/catalog/main/raw/raw_orders",
  );
  await expect(graph(page)).toContainText("This object");
  await expect(graph(page).getByText("Dropped")).toBeVisible();
  await expect(graph(page).getByText("Incomplete")).toBeVisible();
  // A dropped view and an outside path have no page.
  await expect(graph(page).getByRole("link", { name: "v_old" })).toHaveCount(0);
  await expect(graph(page).getByRole("link", { name: /acme-landing/ })).toHaveCount(0);
  await expect(page.getByText(/Recorded: notebooks, SQL and dbt since .*2026/)).toContainText(
    "Not recorded: pipelines",
  );

  const row = page.getByRole("row").filter({ hasText: "raw_orders" });
  await expect(row).toContainText("asha@example.com");
  await expect(row.getByRole("link", { name: "Job run" })).toHaveAttribute(
    "href",
    "/w/acme/jobs/job_nightly/runs/run_1",
  );
  await expect(page.getByRole("row").filter({ hasText: "acme-landing" })).toContainText(
    "Through objects you cannot see",
  );
  const asked = stubs.sent.filter((s) => s.path === `${API}/lineage/graph`).map((s) => new URL(s.request.url()));
  expect(asked.map((u) => u.search)).toEqual(["?node=tbl_order&direction=both&depth=3"]);
});

test("self edges and copies are hidden until they are asked for", async ({ page }) => {
  await open(page);
  await expect(graph(page).getByText("order_backup")).toHaveCount(0);
  await page.getByRole("checkbox", { name: "Show copies" }).check();
  await expect(graph(page).getByText("order_backup", { exact: true })).toBeVisible();
  await expect(page.getByRole("img", { name: "Reads and writes itself" })).toHaveCount(0);
  await page.getByRole("checkbox", { name: "Show self edges" }).check();
  await expect(page.getByRole("img", { name: "Reads and writes itself" })).toBeVisible();
});

test("one step more is read from the object at the edge", async ({ page }) => {
  const stubs = await open(page, { [`GET ${API}/lineage/graph`]: [{ json: GRAPH }, { json: STEP }] });
  await expect(graph(page).getByText("board_report")).toHaveCount(0);
  await page.getByRole("button", { name: "Show more connected to main.sales.top_customers" }).click();
  await expect(graph(page).getByRole("link", { name: "board_report" })).toBeVisible();
  const last = stubs.sent.filter((s) => s.path === `${API}/lineage/graph`).at(-1);
  expect(new URL(last?.request.url() ?? "").search).toBe("?node=tbl_top&direction=down&depth=1");
});

test("a step that cannot be read is said, and can be tried again", async ({ page }) => {
  await open(page, {
    [`GET ${API}/lineage/graph`]: [{ json: GRAPH }, refusal(503, "Unavailable"), { json: STEP }],
  });
  await page.getByRole("button", { name: "Show more connected to main.sales.top_customers" }).click();
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(graph(page).getByRole("link", { name: "board_report" })).toBeVisible();
});

test("the connections of one object can be shown alone", async ({ page }) => {
  await open(page);
  const pick = graph(page).getByRole("button", { name: "Connections of main.sales.daily_revenue" });
  await pick.click();
  await expect(pick).toHaveAttribute("aria-pressed", "true");
  await expect(page.locator("tbody tr")).toHaveCount(2);
  await page.getByRole("button", { name: "Show all connections" }).click();
  await expect(page.getByRole("row").filter({ hasText: "raw_orders" })).toBeVisible();
});

test("an object without recorded lineage does not claim that nothing depends on it", async ({ page }) => {
  await open(page, lineagePage(NOTHING));
  await expect(page.getByText("That does not mean nothing depends on it.")).toBeVisible();
  await expect(graph(page)).toHaveCount(0);
});

test("a change is checked before it is made, and hidden effects are always named", async ({ page }) => {
  const stubs = await open(page);
  await page.getByLabel("Change", { exact: true }).selectOption({ label: "Drop a column" });
  await page.getByLabel("Column", { exact: true }).selectOption("amount");
  const answer = page.getByRole("status").filter({ hasText: "This affects" });
  await expect(answer).toContainText("This affects 4 objects:");
  await expect(answer).toContainText("nightly-orders");
  await expect(answer).toContainText("There may be effects on objects you cannot see.");
  const asked = stubs.sent
    .filter((s) => s.path === `${API}/lineage/impact`)
    .map((s) => new URL(s.request.url()).search);
  expect(asked).toEqual(["?node=tbl_order&change=drop_column&column=amount"]);
});

test("a table is dropped with the version that was shown", async ({ page }) => {
  const stubs = await open(page, {
    ...lineagePage(GRAPH, NO_IMPACT),
    [`DELETE ${API}/objects/tbl_order`]: {
      json: { id: "tbl_order", kind: "table", full_name: "main.sales.order", in_trash: true },
    },
  });
  await page.getByRole("button", { name: "Drop", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("No dependent object is recorded.");
  await expect(dialog).toContainText("There may be effects on objects you cannot see.");
  await dialog.getByRole("button", { name: "Drop", exact: true }).click();
  await expect(page.getByText("main.sales.order was dropped")).toBeVisible();
  await expect(page.getByRole("link", { name: "Open Recently deleted" })).toBeVisible();
  const drop = stubs.sent.find((s) => s.method === "DELETE");
  expect(drop?.request.headers()["if-match"]).toBe('"1"');
});

test("a drop still goes ahead when its effects cannot be read, and a changed object is said", async ({ page }) => {
  await open(page, {
    [`GET ${API}/lineage/impact`]: refusal(400, "Bad request"),
    [`DELETE ${API}/objects/tbl_order`]: refusal(412, "The object changed"),
  });
  await page.getByRole("button", { name: "Drop", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("What this affects could not be read. You can go on without it.");
  await dialog.getByRole("button", { name: "Drop", exact: true }).click();
  await expect(dialog).toContainText("The object changed since you opened it.");
});

test("a table is renamed, and its page moves to the new name", async ({ page }) => {
  const renamed = { ...OBJECT_ORDER, name: "orders", full_name: "main.sales.orders", version: 2 };
  const stubs = await open(page, {
    [`POST ${API}/objects/tbl_order:rename`]: [refusal(409, "Name taken"), { json: renamed }],
  });
  await page.getByRole("button", { name: "Rename", exact: true }).click();
  const dialog = page.getByRole("dialog");
  const go = dialog.getByRole("button", { name: "Rename", exact: true });
  await expect(go).toBeDisabled();
  await expect(dialog).toContainText("This affects 4 objects:");
  await dialog.getByLabel("New name").fill("orders");
  await go.click();
  await expect(dialog).toContainText("This schema already has an object with that name.");
  await go.click();
  await expect(page).toHaveURL(/\/catalog\/main\/sales\/orders/);
  expect(stubs.sent.find((s) => s.method === "POST" && s.path.endsWith(":rename"))?.request.postDataJSON()).toEqual({
    name: "orders",
  });
});
