// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A dashboard being arranged in place: order and width with the buttons, the keys and the pointer, a chart from a saved
// query, a text, one saved version at Done, and a save that is refused, late or left out.
import { expect, test, type Page } from "@playwright/test";
import { ALL_RIGHTS, DOCUMENT, editPage, LATE, MEERA, panelState, SALES, SALES_PAGE, WS } from "./dashboards-stubs";
import { COMPUTES, NOW, stubApi, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const ONE = `${WS}/dashboards/${SALES}`;
const CHANGE = `${SALES_PAGE}?change=1`;
type Panel = { id: string; title: string; grid: { x: number; y: number; w: number }; source: object; viz: object };
type Doc = { title: string; panels: Panel[] };

const held = (version: number, document: object) => ({
  id: SALES,
  name: "sales",
  created_by: MEERA,
  created_at: NOW,
  updated_at: NOW,
  version,
  privileges: ALL_RIGHTS,
  document,
});

/** Opens the change mode on a server that keeps what it is sent. `routes` adds answers that go before the stubs'. */
async function open(page: Page, overrides: Overrides = editPage(), path = CHANGE, routes = async () => {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  let version = 3;
  await page.route(`**${ONE}`, (route) => {
    if (route.request().method() === "PATCH" && !overrides[`PATCH ${ONE}`]) {
      const { document } = route.request().postDataJSON() as { document: object };
      version += 1;
      overrides[`GET ${ONE}`] = { json: held(version, document) };
      return route.fulfill({ json: held(version, document) });
    }
    return route.fallback();
  });
  const sent: { match: string | undefined; document: Doc }[] = [];
  page.on("request", (r) => {
    if (r.method() === "PATCH" && new URL(r.url()).pathname === ONE)
      sent.push({ match: r.headers()["if-match"], document: (r.postDataJSON() as { document: Doc }).document });
  });
  await routes();
  await page.goto(path);
  await stubs.settled();
  return { stubs, sent };
}
const button = (page: Page, name: string) => page.getByRole("button", { name, exact: true });
const order = (page: Page) => page.locator(".db-flow--change .db-panel h2");
const width = (page: Page, title: string) => page.getByRole("separator", { name: `Width of ${title}`, exact: true });
/** The panels as a reader meets them: row by row, from the left. */
const read = (doc: Doc | undefined) =>
  [...(doc?.panels ?? [])].sort((a, b) => a.grid.y - b.grid.y || a.grid.x - b.grid.x).map((p) => p.id);

test("Change arranges the dashboard in place, and Done without a change saves nothing", async ({ page }) => {
  const { sent } = await open(page, editPage(), `${SALES_PAGE}?range=last_24h`);
  await page.getByRole("link", { name: "Change", exact: true }).click();
  await expect(page).toHaveURL(/range=last_24h&change=1$/);
  await expect(order(page)).toHaveCount(DOCUMENT.panels.length);
  await expect(button(page, "Reset")).toBeDisabled();
  await button(page, "Done").click();
  // The period chosen before is still chosen.
  await expect(page).toHaveURL(`${SALES_PAGE}?range=last_24h`);
  expect(sent).toEqual([]);
});

test("a panel moves by its buttons, the focus stays, and Done saves one version", async ({ page }) => {
  const { sent } = await open(page);
  await button(page, "Move earlier: Revenue").focus();
  await page.keyboard.press("Enter");
  await expect(order(page).first()).toHaveText("Revenue");
  await expect(page.getByText("Revenue: 1 of 7")).toBeAttached();
  // The first panel cannot go further: the focus is on the button that still works.
  await expect(button(page, "Move earlier: Revenue")).toBeDisabled();
  await expect(button(page, "Move later: Revenue")).toBeFocused();
  await width(page, "Late orders").focus();
  await page.keyboard.press("ArrowLeft");
  await page.keyboard.press("ArrowLeft");
  await expect(width(page, "Late orders")).toHaveAttribute("aria-valuenow", "6");
  await expect(width(page, "Late orders")).toBeFocused();
  expect(sent).toEqual([]);
  await button(page, "Done").click();
  await expect(page).toHaveURL(SALES_PAGE);
  expect(sent).toHaveLength(1);
  expect(sent[0]?.match).toMatch(/^"?3"?$/);
  expect(read(sent[0]?.document).slice(0, 2)).toEqual(["revenue", "orders"]);
  expect(sent[0]?.document.panels.find((p) => p.id === "late")?.grid.w).toBe(6);
  await expect(page.locator(".db-flow .db-panel h2").first()).toHaveText("Revenue");
});

test("a removed panel can be put back, and Reset undoes everything", async ({ page }) => {
  const { sent } = await open(page);
  await button(page, "Remove: Margin").click();
  await button(page, "Remove: About").click();
  await expect(order(page)).toHaveCount(5);
  await expect(button(page, "Remove: Orders by day")).toBeFocused();
  await button(page, "Add Margin").click();
  await expect(order(page).last()).toHaveText("Margin");
  await button(page, "Reset").click();
  await expect(order(page)).toHaveText(DOCUMENT.panels.map((p) => p.title));
  await expect(button(page, "Reset")).toBeDisabled();
  await button(page, "Remove: About").click();
  await button(page, "Done").click();
  await expect(page).toHaveURL(SALES_PAGE);
  expect(read(sent[0]?.document)).not.toContain("about");
  expect(sent[0]?.document.panels).toHaveLength(6);
});

test("the pointer drags a panel by its head and its edge", async ({ page }) => {
  await open(page);
  const head = (title: string) => page.getByRole("region", { name: title, exact: true }).locator(".db-panel-head");
  const from = await head("Orders").boundingBox();
  const to = await page.getByRole("region", { name: "Revenue", exact: true }).boundingBox();
  if (!from || !to) throw new Error("a panel is not on the page");
  await page.mouse.move(from.x + 40, from.y + from.height / 2);
  await page.mouse.down();
  await page.mouse.move(to.x + to.width - 10, to.y + 20, { steps: 8 });
  await page.mouse.up();
  await expect(order(page)).toHaveText(["Revenue", "Orders", ...DOCUMENT.panels.slice(2).map((p) => p.title)]);

  const edge = await width(page, "Orders by day").boundingBox();
  const grid = await page.locator(".db-flow--change").boundingBox();
  if (!edge || !grid) throw new Error("the edge is not on the page");
  const y = edge.y + edge.height / 2;
  await page.mouse.move(edge.x + edge.width / 2, y);
  await page.mouse.down();
  await page.mouse.move(edge.x - grid.width / 6, y, { steps: 8 });
  await page.mouse.up();
  await expect(width(page, "Orders by day")).toHaveAttribute("aria-valuenow", "6");
});

test("a panel that goes to the next row while it is made wider follows the pointer", async ({ page }) => {
  const half = DOCUMENT.panels.slice(0, 2).map((p, i) => ({ ...p, grid: { x: 6 * i, y: 0, w: 6, h: 4 } }));
  await open(page, editPage({ panels: half }));
  const second = width(page, half[1]?.title ?? "");
  const edge = await second.boundingBox();
  const grid = await page.locator(".db-flow--change").boundingBox();
  if (!edge || !grid) throw new Error("the edge is not on the page");
  const [x, y, column] = [edge.x + edge.width / 2, edge.y + edge.height / 2, grid.width / 12];
  await page.mouse.move(x, y);
  await page.mouse.down();
  // Wider than the row has room for: it starts the next one, at the left.
  await page.mouse.move(x + column, y, { steps: 4 });
  await expect(second).toHaveAttribute("aria-valuenow", "7");
  await page.mouse.move(x + column + 4, y, { steps: 2 });
  await expect(second).toHaveAttribute("aria-valuenow", "7");
  await page.mouse.move(x - column, y, { steps: 4 });
  await page.mouse.up();
  await expect(second).toHaveAttribute("aria-valuenow", "5");
});

test("a chart from a saved query shows its rows first, and is on the dashboard after Done", async ({ page }) => {
  test.setTimeout(120_000);
  const { stubs, sent } = await open(page);
  await button(page, "New chart from a query").click();
  const dialog = page.getByRole("dialog", { name: "New chart" });
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(dialog.getByRole("alert")).toHaveText("Choose a query.");
  await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
  await expect(dialog.getByLabel("Name")).toHaveValue("Late orders by customer");
  // Choosing one runs nothing: the arrow keys pass others on the way.
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(dialog.getByRole("alert")).toHaveText("Run the query first.");
  expect(stubs.sent.filter((s) => s.path === `${WS}/statements`)).toHaveLength(0);
  await dialog.getByRole("button", { name: "Run" }).click();
  // Bars of the first number that is not an id, by customer.
  await expect(dialog.getByRole("group", { name: /bar chart, 3 bars/ })).toContainText("Lindqvist AB");
  await fitsEverywhere(page, dialog, { modal: true });
  const ran = stubs.sent.filter((s) => s.path === `${WS}/statements` && s.request.method() === "POST");
  expect(ran.map((s) => s.request.postDataJSON() as object)).toMatchObject([
    { text: "SELECT * FROM late", compute: "bi", read_only: true },
  ]);
  await dialog.getByLabel("Name").fill("Who waits");
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(order(page).last()).toHaveText("Who waits");
  await button(page, "Done").click();
  await expect(page).toHaveURL(SALES_PAGE);
  await expect(page.getByRole("region", { name: "Who waits", exact: true })).toBeVisible();
  expect(sent).toHaveLength(1);
  expect(sent[0]?.document.panels.at(-1)).toMatchObject({
    title: "Who waits",
    source: { type: "saved_query", name: "late_orders_by_customer" },
    viz: { type: "bar", x: "customer", y: ["days_late"] },
  });
});

test("Run stands where the rows come, and is there again only when it failed", async ({ page }) => {
  const overrides = editPage();
  await open(page, overrides);
  await button(page, "New chart from a query").click();
  const dialog = page.getByRole("dialog", { name: "New chart" });
  const preview = dialog.getByRole("group", { name: "Preview" });
  const run = dialog.getByRole("button", { name: /^Run/ });
  await expect(run).toHaveCount(0);
  await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
  await expect(preview).toContainText("Run the query to see its rows here.");
  await expect(preview.getByRole("button")).toHaveText("Run");
  const works = overrides[`POST ${WS}/statements`]!;
  overrides[`POST ${WS}/statements`] = { status: 503, json: { error: { code: "unavailable", message: "busy" } } };
  await run.press("Enter");
  await expect(preview.getByRole("button")).toHaveText("Run again");
  await expect(preview).toBeFocused();
  overrides[`POST ${WS}/statements`] = works;
  await run.click();
  await expect(preview.getByRole("group", { name: /bar chart, 3 bars/ })).toBeVisible();
  await expect(run).toHaveCount(0);
});

test("a query that the server does not take as a read cannot be a chart", async ({ page }) => {
  const error = { class: "KRISHIV_STATEMENT_READ_ONLY", message: "Writing needs a request without `read_only`" };
  const { stubs } = await open(page, { ...editPage(), ...panelState("late", { state: "failed", error }) });
  await button(page, "New chart from a query").click();
  const dialog = page.getByRole("dialog", { name: "New chart" });
  await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
  await dialog.getByRole("button", { name: "Run" }).click();
  await expect(dialog.getByRole("group", { name: "Preview" })).toContainText("A chart only reads tables");
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(dialog.getByRole("alert")).toContainText("A chart only reads tables");
  await expect(order(page)).toHaveCount(DOCUMENT.panels.length);
  const ran = stubs.sent.find((s) => s.path === `${WS}/statements` && s.request.method() === "POST");
  expect(ran?.request.postDataJSON()).toMatchObject({ read_only: true });
});

test("a query somebody saved after it was run is run again before it is added", async ({ page }) => {
  const overrides = editPage();
  const { stubs } = await open(page, overrides);
  await button(page, "New chart from a query").click();
  const dialog = page.getByRole("dialog", { name: "New chart" });
  const preview = dialog.getByRole("group", { name: /bar chart, 3 bars/ });
  await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
  await dialog.getByRole("button", { name: "Run" }).click();
  await expect(preview).toBeVisible();
  const sql = "SELECT * FROM late WHERE days_late > 3";
  overrides[`GET ${WS}/saved-queries/${LATE}`] = {
    json: { ...held(9, { version: 1, title: "Late", sql }), id: LATE },
  };
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(dialog.getByRole("alert")).toHaveText(
    "Somebody changed this query meanwhile. Run it again to see its rows.",
  );
  await expect(preview).toHaveCount(0);
  await expect(order(page)).toHaveCount(DOCUMENT.panels.length);
  await dialog.getByRole("button", { name: "Run" }).click();
  await expect(preview).toBeVisible();
  await expect(dialog.getByRole("alert")).toHaveCount(0);
  const ran = stubs.sent.filter((s) => s.path === `${WS}/statements` && s.request.method() === "POST");
  expect(ran.map((s) => (s.request.postDataJSON() as { text: string }).text)).toEqual(["SELECT * FROM late", sql]);
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(order(page)).toHaveCount(DOCUMENT.panels.length + 1);
});

test("a query deleted and made again under its name is run again, also at the same version", async ({ page }) => {
  const overrides = editPage();
  const summaries = (overrides[`GET ${WS}/saved-queries`] as { json: { items: object[] } }).json.items;
  const first = { ...held(1, { version: 1, title: "Late", sql: "SELECT * FROM late" }), id: LATE };
  overrides[`GET ${WS}/saved-queries/${LATE}`] = { json: first };
  await open(page, overrides);
  await button(page, "New chart from a query").click();
  const dialog = page.getByRole("dialog", { name: "New chart" });
  await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
  await dialog.getByRole("button", { name: "Run" }).click();
  await expect(dialog.getByRole("group", { name: /bar chart, 3 bars/ })).toBeVisible();
  const again = "sqry_01jf0aga1n0000000000000000";
  overrides[`GET ${WS}/saved-queries`] = { json: { items: [{ ...summaries[0], id: again }] } };
  overrides[`GET ${WS}/saved-queries/${again}`] = { json: { ...first, id: again } };
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(dialog.getByRole("alert")).toHaveText(
    "Somebody changed this query meanwhile. Run it again to see its rows.",
  );
  await expect(order(page)).toHaveCount(DOCUMENT.panels.length);
});

test("the preview of a query made again under its name does not show the rows of the deleted one", async ({ page }) => {
  const overrides = editPage();
  const summaries = (overrides[`GET ${WS}/saved-queries`] as { json: { items: object[] } }).json.items;
  const first = { ...held(1, { version: 1, title: "Late", sql: "SELECT * FROM late" }), id: LATE };
  overrides[`GET ${WS}/saved-queries/${LATE}`] = { json: first };
  await open(page, overrides);
  await button(page, "New chart from a query").click();
  const dialog = page.getByRole("dialog", { name: "New chart" });
  await dialog.getByLabel("Show as").selectOption({ label: "Table" });
  await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
  await dialog.getByRole("button", { name: "Run" }).click();
  await expect(dialog.getByText("Lindqvist AB")).toBeVisible();
  const again = "sqry_01jf0aga1n0000000000000000";
  overrides[`GET ${WS}/saved-queries`] = { json: { items: [{ ...summaries[0], id: again }] } };
  overrides[`GET ${WS}/saved-queries/${again}`] = { json: { ...first, id: again } };
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(dialog.getByRole("alert")).toContainText("Somebody changed this query meanwhile.");
  const next = { id: "st-slow", compute: "bi", submitted_at: NOW };
  overrides[`POST ${WS}/statements`] = { json: { ...next, state: "queued" } };
  overrides[`GET ${WS}/statements/st-slow`] = { json: { ...next, state: "running" } };
  // Each step is held: the read of the query, the submission, and then the statement runs.
  const hold = async (url: string) => {
    let letGo = () => {};
    const held = new Promise<void>((done) => (letGo = done));
    await page.route(`**${url}`, async (route) => {
      await held;
      await route.fallback();
    });
    return letGo;
  };
  const read = await hold(`${WS}/saved-queries/${again}`);
  const submit = await hold(`${WS}/statements`);
  const noOld = async () => {
    await expect(dialog.getByText(/^Loading /)).toBeAttached();
    await expect(dialog.getByText("Lindqvist AB")).toHaveCount(0);
  };
  const reading = page.waitForRequest((r) => r.url().endsWith(`/saved-queries/${again}`));
  await dialog.getByRole("button", { name: "Run" }).click();
  await reading;
  await noOld();
  const submitting = page.waitForRequest((r) => r.method() === "POST" && r.url().endsWith("/statements"));
  read();
  await submitting;
  await noOld();
  const asked = page.waitForRequest((r) => r.url().endsWith("/statements/st-slow"));
  submit();
  await asked;
  await noOld();
});

test("a table waits for the end of its run: until then the query may be one that writes", async ({ page }) => {
  const overrides = { ...editPage(), ...panelState("late", { state: "running" }) };
  await open(page, overrides);
  await button(page, "New chart from a query").click();
  const dialog = page.getByRole("dialog", { name: "New chart" });
  await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
  await dialog.getByLabel("Show as").selectOption({ label: "Table" });
  await dialog.getByRole("button", { name: "Run" }).click();
  await expect(dialog.getByRole("button", { name: "Run" })).toHaveCount(0);
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(dialog.getByRole("alert")).toHaveText("The rows are still being read.");
  await expect(order(page)).toHaveCount(DOCUMENT.panels.length);
});

test("a new chart runs again on the compute that somebody else gave the dashboard", async ({ page }) => {
  const overrides = editPage();
  const { stubs } = await open(page, overrides);
  await button(page, "New chart from a query").click();
  const dialog = page.getByRole("dialog", { name: "New chart" });
  await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
  await dialog.getByRole("button", { name: "Run" }).click();
  await expect(dialog.getByRole("group", { name: /bar chart, 3 bars/ })).toBeVisible();
  await dialog.getByLabel("Name").fill("Who waits");
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(dialog).toHaveCount(0);
  overrides[`PATCH ${ONE}`] = { status: 412, json: { error: { code: "PRECONDITION_FAILED", message: "stale" } } };
  overrides[`GET ${ONE}`] = { json: held(5, { ...DOCUMENT, compute: "etl-m" }) };
  await button(page, "Done").click();
  await expect(page.getByRole("alert").filter({ hasText: "Somebody else saved this dashboard" })).toBeVisible();
  const added = page.getByRole("region", { name: "Who waits", exact: true });
  await expect(added.getByRole("group", { name: /bar chart, 3 bars/ })).toBeVisible();
  const ran = () =>
    stubs.sent
      .filter((s) => s.path === `${WS}/statements` && s.request.method() === "POST")
      .map((s) => (s.request.postDataJSON() as { compute: string }).compute);
  await expect.poll(ran).toEqual(["bi", "etl-m"]);
  await expect(added.getByRole("group", { name: /bar chart, 3 bars/ })).toBeVisible();
});

/** A chart of the saved query of late orders, added and not saved. */
async function addLate(page: Page) {
  await button(page, "New chart from a query").click();
  const dialog = page.getByRole("dialog", { name: "New chart" });
  await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
  await dialog.getByRole("button", { name: "Run" }).click();
  await expect(dialog.getByRole("group", { name: /bar chart, 3 bars/ })).toBeVisible();
  await dialog.getByLabel("Name").fill("Who waits");
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(dialog).toHaveCount(0);
}

/** The saved query reads the region, and a chart of it is added, with EU chosen unless `path` says otherwise. */
async function addByRegion(page: Page, path = `${SALES_PAGE}?v.region=EU&change=1`) {
  const overrides = editPage();
  const list = (overrides[`GET ${WS}/saved-queries`] as { json: { items: object[] } }).json.items;
  const sql = "SELECT * FROM late WHERE region = :region";
  const document = { version: 1, title: "Late", sql, parameters: [{ name: "region", type: "string" }] };
  overrides[`GET ${WS}/saved-queries/${LATE}`] = { json: { ...list[0], document } };
  const opened = await open(page, overrides, path);
  await button(page, "New chart from a query").click();
  const dialog = page.getByRole("dialog", { name: "New chart" });
  await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
  await dialog.getByRole("button", { name: "Run" }).click();
  await expect(dialog.getByRole("group", { name: /bar chart, 3 bars/ })).toBeVisible();
  await dialog.getByLabel("Name").fill("Who waits");
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(dialog).toHaveCount(0);
  const regions = () =>
    opened.stubs.sent
      .filter((s) => s.path === `${WS}/statements` && s.request.method() === "POST")
      .map(
        (s) =>
          (s.request.postDataJSON() as { parameters: Record<string, { value: unknown }> }).parameters.region?.value,
      );
  /** Somebody else saves these filters first. */
  const saveFirst = async (variables: object[]) => {
    overrides[`PATCH ${ONE}`] = { status: 412, json: { error: { code: "PRECONDITION_FAILED", message: "stale" } } };
    overrides[`GET ${ONE}`] = { json: held(5, { ...DOCUMENT, variables }) };
    await button(page, "Done").click();
    await expect(page.getByRole("alert").filter({ hasText: "Somebody else saved this dashboard" })).toBeVisible();
    delete overrides[`PATCH ${ONE}`];
  };
  return { ...opened, overrides, regions, saveFirst };
}

test("a new chart runs again when somebody else takes the chosen value out of its filter", async ({ page }) => {
  const { regions, saveFirst } = await addByRegion(page);
  expect(regions()).toEqual(["EU"]);
  await saveFirst(
    DOCUMENT.variables.map((v) => (v.name === "region" ? { ...v, kind: { type: "list", values: ["US"] } } : v)),
  );
  // Without the choice the filter means all: once to try the saved values at Done, once for the chart's new rows.
  await expect.poll(regions).toEqual(["EU", null, null]);
});

test("a new chart whose filter somebody else removed says so, and is not saved", async ({ page }) => {
  const { sent, saveFirst } = await addByRegion(page);
  await saveFirst(DOCUMENT.variables.filter((v) => v.name !== "region"));
  const added = page.getByRole("region", { name: "Who waits", exact: true });
  await expect(added).toContainText("This query reads a value this dashboard does not have.");
  await expect(added.getByRole("group", { name: /bar chart/ })).toHaveCount(0);
  const before = sent.length;
  await button(page, "Done").click();
  await expect(page.getByRole("alert").filter({ hasText: "Not saved yet" })).toContainText(
    "Who waits: it reads a value this dashboard does not have.",
  );
  expect(sent).toHaveLength(before);
  await button(page, "Remove: Who waits").click();
  await expect(page.getByRole("alert").filter({ hasText: "Not saved yet" })).toHaveCount(0);
});

test("nothing can be moved while it is being saved", async ({ page }) => {
  let answer = () => {};
  const gate = new Promise<void>((go) => (answer = go));
  await open(page);
  await page.route(`**${ONE}`, async (route) => {
    if (route.request().method() === "PATCH") await gate;
    return route.fallback();
  });
  await button(page, "Remove: About").click();
  await button(page, "Done").click();
  await expect(page.locator(".db-arrange")).toHaveAttribute("inert");
  answer();
  await expect(page).toHaveURL(SALES_PAGE);
});

test("a move made while it is being saved goes on once it is saved, and not when it is refused", async ({ page }) => {
  const overrides = editPage();
  await open(page, overrides);
  const held: (() => void)[] = [];
  let refuse = true;
  await page.route(`**${ONE}`, async (route) => {
    if (route.request().method() !== "PATCH") return route.fallback();
    await new Promise<void>((go) => held.push(go));
    if (refuse) return route.fulfill({ status: 500, json: { error: { code: "internal", message: "x" } } });
    return route.fallback();
  });
  const leave = page.getByRole("dialog", { name: "Leave without saving?" });
  const saveAndGo = async () => {
    await button(page, "Done").click();
    await expect(page.locator(".db-arrange")).toHaveAttribute("inert");
    await page.getByRole("link", { name: "Dashboards", exact: true }).first().click();
    // SvelteKit lets the browser paint after a click on a link, and only then asks the page whether it may be left. An
    // answer before that would be one to a save nobody has left yet.
    await page.evaluate(
      () => new Promise<void>((go) => requestAnimationFrame(() => setTimeout(() => setTimeout(go, 0), 0))),
    );
    await expect(leave).toHaveCount(0);
    await expect(page).toHaveURL(CHANGE);
    await expect.poll(() => held.length).toBe(1);
    held.pop()?.();
  };
  await button(page, "Remove: About").click();
  await saveAndGo();
  await expect(page.locator(".db-arrange")).not.toHaveAttribute("inert");
  await expect(page).toHaveURL(CHANGE);
  await expect(page.getByRole("main").getByRole("alert").first()).toBeVisible();
  await expect(leave).toHaveCount(0);
  refuse = false;
  await saveAndGo();
  await expect(page).toHaveURL("/w/acme/dashboards");
});

for (const gone of [false, true])
  test(`a chart that needs a period is not added while another chart ${gone ? "has a query this person cannot read" : "has times of its own"}`, async ({
    page,
  }) => {
    const own = "sqry_01jf0b7c4de500000000000000";
    const list = (editPage()[`GET ${WS}/saved-queries`] as { json: { items: object[] } }).json.items;
    const at = { name: "time_from", type: "timestamp" };
    const sql = "SELECT * FROM late WHERE at >= :time_from";
    const kept = { ...DOCUMENT.panels[0], id: "kept", title: "Orders since May" };
    const overrides: Overrides = {
      ...editPage({
        panels: [{ ...kept, source: { type: "saved_query", name: "own_times" } }],
        variables: [],
        time_range: null,
      }),
      [`GET ${WS}/saved-queries/${LATE}`]: {
        json: { ...held(1, { version: 1, title: "Late", sql, parameters: [at] }), id: LATE },
      },
      [`GET ${WS}/saved-queries`]: {
        json: { items: [...list, ...(gone ? [] : [{ ...list[0], id: own, name: "own_times" }])] },
      },
      [`GET ${WS}/saved-queries/${own}`]: {
        json: {
          ...held(1, { version: 1, title: "Own", sql, parameters: [{ ...at, default: "2026-05-01T00:00:00Z" }] }),
          id: own,
        },
      },
    };
    const { sent } = await open(page, overrides);
    await button(page, "New chart from a query").click();
    const dialog = page.getByRole("dialog", { name: "New chart" });
    await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
    await dialog.getByRole("button", { name: "Run" }).click();
    await expect(dialog.getByRole("group", { name: /bar chart, 3 bars/ })).toBeVisible();
    await dialog.getByRole("button", { name: "Add" }).click();
    await expect(dialog.getByRole("alert")).toContainText("these would then show other rows: Orders since May.");
    await expect(order(page)).toHaveCount(1);
    expect(sent).toHaveLength(0);
    if (gone) return;
    // Its times are read as they are now, not as they were a moment ago.
    overrides[`GET ${WS}/saved-queries/${own}`] = {
      json: { ...held(2, { version: 1, title: "Own", sql, parameters: [at] }), id: own },
    };
    await dialog.getByRole("button", { name: "Add" }).click();
    await expect(dialog).toHaveCount(0);
    await expect(order(page)).toHaveCount(2);
  });

test("a chart that reads the period gives a new dashboard its period", async ({ page }) => {
  const late = `GET ${WS}/saved-queries/${LATE}`;
  const sql = "SELECT * FROM late WHERE at >= :time_from AND at < :time_to";
  const parameters = ["time_from", "time_to"].map((name) => ({ name, type: "timestamp" }));
  const { stubs, sent } = await open(page, {
    ...editPage({ panels: [], variables: [], time_range: null }),
    [late]: { json: { ...held(1, { version: 1, title: "Late", sql, parameters }), id: LATE } },
  });
  await button(page, "New chart from a query").click();
  const dialog = page.getByRole("dialog", { name: "New chart" });
  await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
  await dialog.getByRole("button", { name: "Run" }).click();
  await expect(dialog.getByRole("group", { name: /bar chart, 3 bars/ })).toBeVisible();
  const ran = stubs.sent.find((s) => s.path === `${WS}/statements` && s.request.method() === "POST");
  type Ran = { text: string; parameters: Record<string, { value: string; type: string }> };
  const { text, parameters: values } = ran?.request.postDataJSON() as Ran;
  expect(text).toBe(sql);
  expect(values.time_from?.type).toBe("TIMESTAMP");
  expect(Date.parse(values.time_to?.value ?? "") - Date.parse(values.time_from?.value ?? "")).toBe(7 * 86_400_000);
  await dialog.getByRole("button", { name: "Add" }).click();
  await button(page, "Done").click();
  await expect(page.getByRole("combobox", { name: "Period" })).toHaveValue("last_7d");
  expect(sent[0]?.document).toMatchObject({ time_range: "last_7d" });
});

test("a new chart whose period somebody else removed says so, and is not saved", async ({ page }) => {
  const sql = "SELECT * FROM late WHERE at >= :time_from";
  const parameters = [{ name: "time_from", type: "timestamp" }];
  const overrides = editPage({ time_range: "last_7d" });
  overrides[`GET ${WS}/saved-queries/${LATE}`] = {
    json: { ...held(1, { version: 1, title: "Late", sql, parameters }), id: LATE },
  };
  const { sent } = await open(page, overrides);
  await addLate(page);
  overrides[`PATCH ${ONE}`] = { status: 412, json: { error: { code: "PRECONDITION_FAILED", message: "stale" } } };
  overrides[`GET ${ONE}`] = { json: held(5, { ...DOCUMENT, time_range: null }) };
  await button(page, "Done").click();
  await expect(page.getByRole("alert").filter({ hasText: "Somebody else saved this dashboard" })).toBeVisible();
  delete overrides[`PATCH ${ONE}`];
  const before = sent.length;
  await button(page, "Done").click();
  await expect(page.getByRole("alert").filter({ hasText: "Not saved yet" })).toContainText(
    "Who waits: it reads a value this dashboard does not have.",
  );
  expect(sent).toHaveLength(before);
});

/** The late query as somebody saves it, and the run it then gets: another statement, with these columns and one row. */
function changeLate(overrides: Overrides, columns: [string, string][], state = "succeeded") {
  const sql = "SELECT * FROM late WHERE days_late > 3";
  const next = { id: "st-next", compute: "bi", submitted_at: NOW };
  overrides[`GET ${WS}/saved-queries/${LATE}`] = {
    json: { ...held(9, { version: 1, title: "Late", sql }), id: LATE },
  };
  overrides[`POST ${WS}/statements`] = { json: { ...next, state: "queued" } };
  const ends = (to: string) => {
    overrides[`GET ${WS}/statements/st-next`] = {
      json: { ...next, state: to, ...(to === "failed" && { error: { class: "DIVIDE_BY_ZERO", message: "Zero" } }) },
    };
  };
  ends(state);
  overrides[`GET ${WS}/statements/st-next/result`] = {
    json: {
      columns: columns.map(([name, type]) => ({ name, type })),
      rows: [columns.map(([, type]) => (type === "string" ? "Orchard" : 2))],
    },
  };
  return { sql, ends };
}
const notYet = (page: Page) => page.getByRole("alert").filter({ hasText: "Not saved yet" });
const waits = (page: Page) => page.getByRole("region", { name: "Who waits", exact: true });

test("a chart whose query somebody changed is saved only once its new rows are there", async ({ page }) => {
  const overrides = editPage();
  const { stubs, sent } = await open(page, overrides);
  await addLate(page);
  const { sql, ends } = changeLate(
    overrides,
    [
      ["order_id", "bigint"],
      ["customer", "string"],
      ["days_late", "int"],
    ],
    "running",
  );
  await button(page, "Done").click();
  await expect(notYet(page)).toContainText("Who waits: somebody changed its query. It runs again");
  const ran = stubs.sent.filter((s) => s.path === `${WS}/statements` && s.request.method() === "POST");
  expect(ran.map((s) => (s.request.postDataJSON() as { text: string }).text)).toEqual(["SELECT * FROM late", sql]);
  await button(page, "Done").click();
  await expect(notYet(page)).toContainText("Who waits: its new rows are still being read");
  expect(sent).toHaveLength(0);
  ends("succeeded");
  await expect(waits(page).getByRole("group", { name: /bar chart, 1 bar/ })).toBeVisible();
  await button(page, "Done").click();
  await expect(page).toHaveURL(SALES_PAGE);
  expect(sent).toHaveLength(1);
});

test("a chart whose changed query fails or lacks its columns is not saved", async ({ page }) => {
  const overrides = editPage();
  const { stubs, sent } = await open(page, overrides);
  await addLate(page);
  changeLate(overrides, [["region", "string"]], "failed");
  const runs = () => stubs.sent.filter((s) => s.path === `${WS}/statements` && s.request.method() === "POST").length;
  await button(page, "Done").click();
  await expect(notYet(page)).toContainText("It runs again: look at its rows");
  await expect(waits(page)).toContainText("Zero");
  overrides[`POST ${WS}/statements`] = { json: { id: "st-more", compute: "bi", submitted_at: NOW, state: "queued" } };
  overrides[`GET ${WS}/statements/st-more`] = {
    json: { id: "st-more", compute: "bi", submitted_at: NOW, state: "succeeded" },
  };
  overrides[`GET ${WS}/statements/st-more/result`] = overrides[`GET ${WS}/statements/st-next/result`] ?? {};
  await button(page, "Done").click();
  await expect(notYet(page)).toContainText("Who waits: its new rows could not be read.");
  expect(runs()).toBe(3);
  await expect(waits(page)).not.toContainText("Zero");
  await button(page, "Done").click();
  await expect(notYet(page)).toContainText(
    /Who waits: somebody changed its query, and it has no column “\w+” any more/,
  );
  expect(sent).toHaveLength(0);
  await button(page, "Remove: Who waits").click();
  await button(page, "Done").click();
  await expect(page).toHaveURL(SALES_PAGE);
  expect(sent).toHaveLength(0);
});

test("a chart whose number somebody made a text of is not saved", async ({ page }) => {
  const overrides = editPage();
  const { sent } = await open(page, overrides);
  await addLate(page);
  changeLate(overrides, [
    ["order_id", "string"],
    ["customer", "string"],
    ["days_late", "string"],
  ]);
  await button(page, "Done").click();
  await expect(notYet(page)).toContainText("It runs again: look at its rows");
  await button(page, "Done").click();
  await expect(notYet(page)).toContainText(
    /Who waits: somebody changed its query, and its column “\w+” holds no numbers any more/,
  );
  expect(sent).toHaveLength(0);
});

test("a chart whose query cannot be read before the save is not saved until it can", async ({ page }) => {
  const overrides = editPage();
  const { sent } = await open(page, overrides);
  await addLate(page);
  const query = `GET ${WS}/saved-queries/${LATE}`;
  const before = overrides[query] ?? {};
  overrides[query] = { status: 500, json: { error: { code: "INTERNAL", message: "x" } } };
  await button(page, "Done").click();
  await expect(notYet(page)).toContainText("Who waits: its query could not be read.");
  expect(sent).toHaveLength(0);
  overrides[query] = before;
  await button(page, "Done").click();
  await expect(page).toHaveURL(SALES_PAGE);
  expect(sent).toHaveLength(1);
});

test("a chart that runs only with the value in the address is not saved", async ({ page }) => {
  const kind = { type: "text" };
  const overrides = editPage({ variables: [{ name: "least", label: "At least", kind }] });
  const sql = "SELECT * FROM late WHERE days_late >= :least";
  const parameters = [{ name: "least", type: "long" }];
  overrides[`GET ${WS}/saved-queries/${LATE}`] = {
    json: { ...held(1, { version: 1, title: "Late", sql, parameters }), id: LATE },
  };
  const { sent } = await open(page, overrides, `${SALES_PAGE}?v.least=5&change=1`);
  await addLate(page);
  await button(page, "Done").click();
  await expect(notYet(page)).toContainText("Who waits: it runs only with the filter values chosen now.");
  expect(sent).toHaveLength(0);
});

/** From now on a run is this one; it ends, or not yet, as `ends` says. */
function startRun(overrides: Overrides) {
  const run = { id: "st-start", compute: "bi", submitted_at: NOW };
  overrides[`POST ${WS}/statements`] = { json: { ...run, state: "queued" } };
  return (state: string) => {
    const error = state === "failed" && { error: { class: "DIVIDE_BY_ZERO", message: "Division by zero" } };
    overrides[`GET ${WS}/statements/st-start`] = { json: { ...run, state, ...error } };
  };
}

test("a chart tried with a chosen value is not saved while it fails with the saved one", async ({ page }) => {
  const { overrides, regions, sent } = await addByRegion(page);
  const ends = startRun(overrides);
  ends("failed");
  await button(page, "Done").click();
  await expect(notYet(page)).toContainText("Who waits: it fails with the period and the filter values this dashboard");
  await expect(notYet(page)).toContainText("Division by zero");
  expect(regions()).toEqual(["EU", null]);
  expect(sent).toHaveLength(0);
  // The rows of the chosen value stay.
  await expect(waits(page).getByRole("group", { name: /bar chart, 3 bars/ })).toBeVisible();
  // A run that failed is made again, one that ended well is not.
  ends("succeeded");
  await button(page, "Done").click();
  await expect(page).toHaveURL(`${SALES_PAGE}?v.region=EU`);
  expect(regions()).toEqual(["EU", null, null]);
  expect(sent).toHaveLength(1);
});

test("a chart whose run with the saved values takes long is saved once it has ended", async ({ page }) => {
  const { overrides, regions, sent } = await addByRegion(page);
  const ends = startRun(overrides);
  ends("running");
  await button(page, "Done").click();
  await expect(notYet(page)).toContainText("Who waits: it is being tried with", { timeout: 15_000 });
  expect(sent).toHaveLength(0);
  ends("succeeded");
  await button(page, "Done").click();
  await expect(page).toHaveURL(`${SALES_PAGE}?v.region=EU`);
  expect(regions()).toEqual(["EU", null]);
  expect(sent).toHaveLength(1);
});

test("a chart tried with the saved values is not run again at Done", async ({ page }) => {
  const { regions, sent } = await addByRegion(page, CHANGE);
  await button(page, "Done").click();
  await expect(page).toHaveURL(SALES_PAGE);
  expect(regions()).toEqual([null]);
  expect(sent).toHaveLength(1);
});

test("a chart whose run on somebody else's new compute failed is not saved until one ends well", async ({ page }) => {
  const overrides = editPage();
  const { sent } = await open(page, overrides);
  await addLate(page);
  overrides[`PATCH ${ONE}`] = { status: 412, json: { error: { code: "PRECONDITION_FAILED", message: "stale" } } };
  overrides[`GET ${ONE}`] = { json: held(5, { ...DOCUMENT, compute: "etl-m" }) };
  const next = { id: "st-next", compute: "etl-m", submitted_at: NOW };
  const answered = overrides[`POST ${WS}/statements`];
  if (!answered) throw new Error("the page runs a new chart");
  overrides[`POST ${WS}/statements`] = { json: { ...next, state: "queued" } };
  overrides[`GET ${WS}/statements/st-next`] = {
    json: { ...next, state: "failed", error: { class: "DIVIDE_BY_ZERO", message: "Zero" } },
  };
  await button(page, "Done").click();
  await expect(page.getByRole("alert").filter({ hasText: "Somebody else saved this dashboard" })).toBeVisible();
  await expect(waits(page)).toContainText("DIVIDE_BY_ZERO");
  delete overrides[`PATCH ${ONE}`];
  const before = sent.length;
  await button(page, "Done").click();
  await expect(notYet(page)).toContainText("Who waits: its new rows could not be read.");
  expect(sent).toHaveLength(before);
  overrides[`POST ${WS}/statements`] = answered;
  // Its last run failed too, so it runs again, and this one ends well.
  await button(page, "Done").click();
  await expect(notYet(page)).toContainText("Who waits: its new rows could not be read.");
  await expect(waits(page).getByRole("group", { name: /bar chart, 3 bars/ })).toBeVisible();
  await button(page, "Done").click();
  await expect(page).toHaveURL(SALES_PAGE);
  expect(sent).toHaveLength(before + 1);
});

test("a stored chart whose query got times of its own keeps a new period from being saved", async ({ page }) => {
  const other = "sqry_01jf0b7c4de500000000000000";
  const list = (editPage()[`GET ${WS}/saved-queries`] as { json: { items: object[] } }).json.items;
  const at = { name: "time_from", type: "timestamp" };
  const stored = { ...DOCUMENT.panels[0], id: "kept", title: "Orders", source: { type: "saved_query", name: "all" } };
  const all = (document: object) => ({
    json: { ...held(1, { version: 1, title: "All", sql: "SELECT 1", ...document }), id: other },
  });
  const overrides: Overrides = {
    ...editPage({ panels: [stored], variables: [], time_range: null }),
    [`GET ${WS}/saved-queries`]: { json: { items: [...list, { ...list[0], id: other, name: "all" }] } },
    [`GET ${WS}/saved-queries/${other}`]: all({}),
    [`GET ${WS}/saved-queries/${LATE}`]: {
      json: {
        ...held(1, { title: "Late", sql: "SELECT * FROM late WHERE at >= :time_from", parameters: [at] }),
        id: LATE,
      },
    },
  };
  const { sent } = await open(page, overrides);
  await addLate(page);
  await expect(order(page)).toHaveCount(2);
  overrides[`GET ${WS}/saved-queries/${other}`] = all({
    sql: "SELECT * FROM orders WHERE at >= :time_from",
    parameters: [{ ...at, default: "2026-05-01T00:00:00Z" }],
  });
  await button(page, "Done").click();
  await expect(notYet(page)).toContainText("Orders: a new chart brings a period");
  expect(sent).toHaveLength(0);
  overrides[`GET ${WS}/saved-queries/${other}`] = all({});
  await button(page, "Done").click();
  await expect(page).toHaveURL(SALES_PAGE);
  expect(sent.at(-1)?.document).toMatchObject({ time_range: "last_7d" });
});

test("rows that could not be fetched are tried again while the panels are arranged", async ({ page }) => {
  const overrides = editPage();
  const kept = overrides[`GET ${WS}/statements/st-by_day/result`];
  overrides[`GET ${WS}/statements/st-by_day/result`] = { status: 500, json: { error: { code: "INTERNAL" } } };
  const { stubs } = await open(page, overrides);
  const again = page.locator(".db-flow--change").getByRole("button", { name: "Try again" });
  await expect(again).toHaveCount(1);
  const runs = () => stubs.sent.filter((s) => s.path === `${ONE}:run`).length;
  const before = runs();
  // As a person does: a part that is inert takes no pointer.
  overrides[`GET ${WS}/statements/st-by_day/result`] = kept as NonNullable<typeof kept>;
  await again.click();
  await expect.poll(runs).toBe(before + 1);
});

test("the period a chart brought goes with it when it is removed", async ({ page }) => {
  const sql = "SELECT * FROM late WHERE at >= :time_from";
  const parameters = [{ name: "time_from", type: "timestamp" }];
  const { sent } = await open(page, {
    ...editPage({ panels: [], variables: [], time_range: null }),
    [`GET ${WS}/saved-queries/${LATE}`]: {
      json: { ...held(1, { version: 1, title: "Late", sql, parameters }), id: LATE },
    },
  });
  await button(page, "New chart from a query").click();
  const dialog = page.getByRole("dialog", { name: "New chart" });
  await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
  await dialog.getByRole("button", { name: "Run" }).click();
  await expect(dialog.getByRole("group", { name: /bar chart, 3 bars/ })).toBeVisible();
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(order(page)).toHaveCount(1);
  // The rows of the preview stay on the page.
  await expect(page.locator(".db-flow--change").getByRole("group", { name: /bar chart, 3 bars/ })).toBeVisible();
  await expect(button(page, "Reset")).toBeEnabled();
  await page.getByRole("button", { name: /^Remove: / }).click();
  await expect(order(page)).toHaveCount(0);
  await expect(button(page, "Reset")).toBeDisabled();
  await button(page, "Done").click();
  await expect(page).toHaveURL(SALES_PAGE);
  expect(sent).toHaveLength(0);
});

test("rows of somebody else's newer version are not shown under a changed dashboard", async ({ page }) => {
  const overrides = editPage();
  const run = (overrides[`POST ${ONE}:run`] as { json: object }).json;
  let answer = () => {};
  const held5 = new Promise<void>((done) => (answer = done));
  const late5 = () =>
    page.route(`**${ONE}:run`, async (route) => {
      const { version } = route.request().postDataJSON() as { version: number };
      if (version === 5) return route.fulfill({ json: { ...run, version: 5 } });
      await held5;
      return route.fulfill({ status: 412, json: { error: { code: "stale_version", message: "it changed" } } });
    });
  await open(page, overrides, CHANGE, async () => void (await late5()));
  await button(page, "Remove: About").click();
  const late = page.locator(".db-flow--change .db-panel").filter({ hasText: "Late orders" });
  const theirs = DOCUMENT.panels.map((p) => (p.id === "orders" ? { ...p, title: "Paid orders" } : p));
  overrides[`GET ${ONE}`] = { json: held(5, { ...DOCUMENT, panels: theirs }) };
  answer();
  await expect(late).toContainText("Somebody else saved this dashboard meanwhile.");
  await expect(late.getByText("Lindqvist AB")).toHaveCount(0);
  await expect(order(page).first()).toHaveText("Orders");
  // Undone here, theirs is taken as it is, with its rows.
  await button(page, "Reset").click();
  await expect(order(page).first()).toHaveText("Paid orders");
  await expect(late.getByText("Lindqvist AB")).toBeVisible();
});

test("a newer version that cannot be read is said while the dashboard is changed, and Try again reads it", async ({
  page,
}) => {
  const overrides = editPage();
  const run = (overrides[`POST ${ONE}:run`] as { json: object }).json;
  const read = overrides[`GET ${ONE}`] as { json: { version: number } };
  const fails = { status: 500, json: { error: { code: "INTERNAL", message: "no" } } };
  overrides[`GET ${ONE}`] = [read, fails];
  overrides[`POST ${ONE}:run`] = { status: 412, json: { error: { code: "stale_version", message: "it changed" } } };
  await open(page, overrides);
  const failed = page.getByRole("main").getByRole("alert");
  await expect(failed).toHaveCount(1, { timeout: 15_000 });
  await expect(page.locator(".db-flow--change").getByText("The rows could not be read.").first()).toBeVisible();
  const version = read.json.version + 1;
  overrides[`GET ${ONE}`] = { json: { ...read.json, version } };
  overrides[`POST ${ONE}:run`] = { json: { ...run, version } };
  await button(page, "Try again").click();
  const late = page.locator(".db-flow--change .db-panel").filter({ hasText: "Late orders" });
  await expect(late.getByText("Lindqvist AB")).toBeVisible();
  await expect(failed).toHaveCount(0);
});

test("a filter's value is sent beside the query's text, whatever is in it", async ({ page }) => {
  const sql = "-- by shop\nSELECT * FROM late WHERE shop = :shop";
  const shop = { name: "shop", label: "Shop", kind: { type: "text" }, default: "O'Brien" };
  const document = { version: 1, title: "Late", sql, parameters: [{ name: "shop", type: "string" }] };
  const { stubs } = await open(page, {
    ...editPage({ panels: [], variables: [shop], time_range: null }),
    [`GET ${WS}/saved-queries/${LATE}`]: { json: { ...held(1, document), id: LATE } },
  });
  await button(page, "New chart from a query").click();
  const dialog = page.getByRole("dialog", { name: "New chart" });
  await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
  await dialog.getByRole("button", { name: "Run" }).click();
  await expect(dialog.getByRole("group", { name: /bar chart, 3 bars/ })).toBeVisible();
  const ran = stubs.sent.find((s) => s.path === `${WS}/statements` && s.request.method() === "POST");
  expect(ran?.request.postDataJSON()).toMatchObject({
    text: sql,
    parameters: { shop: { value: "O'Brien", type: "STRING" } },
  });
});

test("saved charts that cannot be run say so while the dashboard is changed", async ({ page }) => {
  const fails = { status: 500, json: { error: { code: "internal", message: "x" } } };
  await open(page, { ...editPage(), [`POST ${ONE}:run`]: fails });
  await expect(page.getByRole("main").getByRole("alert")).toHaveCount(1, { timeout: 15_000 });
  await expect(page.locator(".db-flow--change").getByText("The rows could not be read.").first()).toBeVisible();
  await expect(button(page, "Try again")).toBeVisible();
});

test("which number a new chart shows is asked when its query has several", async ({ page }) => {
  const { sent } = await open(page);
  await button(page, "New chart from a query").click();
  const dialog = page.getByRole("dialog", { name: "New chart" });
  await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
  await dialog.getByRole("button", { name: "Run" }).click();
  const number = dialog.getByLabel("Number", { exact: true });
  await expect(number).toHaveValue("days_late");
  await number.selectOption("order_id");
  await dialog.getByLabel("Show as").selectOption({ label: "Table" });
  await expect(number).toHaveCount(0);
  await dialog.getByLabel("Show as").selectOption({ label: "Bars" });
  await expect(number).toHaveValue("order_id");
  await dialog.getByRole("button", { name: "Add" }).click();
  await button(page, "Done").click();
  await expect.poll(() => sent.length).toBe(1);
  expect(sent[0]?.document.panels.at(-1)).toMatchObject({ viz: { type: "bar", x: "customer", y: ["order_id"] } });
});

test("the preview of another query does not show the rows of the one before while it runs", async ({ page }) => {
  const overrides = editPage();
  await open(page, overrides);
  await button(page, "New chart from a query").click();
  const dialog = page.getByRole("dialog", { name: "New chart" });
  await dialog.getByLabel("Show as").selectOption({ label: "Table" });
  await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
  await dialog.getByRole("button", { name: "Run" }).click();
  await expect(dialog.getByText("Lindqvist AB")).toBeVisible();
  const shops = { version: 1, title: "Shops", sql: "SELECT shop FROM shops" };
  const id = "sqry_01jf0sh0ps0000000000000000";
  overrides[`GET ${WS}/saved-queries/${id}`] = { json: { ...held(1, shops), id } };
  const next = { id: "st-slow", compute: "bi", submitted_at: NOW };
  overrides[`POST ${WS}/statements`] = { json: { ...next, state: "queued" } };
  overrides[`GET ${WS}/statements/st-slow`] = { json: { ...next, state: "running" } };
  await dialog.getByLabel("Query").selectOption("shops");
  await dialog.getByRole("button", { name: "Run" }).click();
  await expect(dialog.getByText("Loading Shops")).toBeAttached();
  await expect(dialog.getByText("Lindqvist AB")).toHaveCount(0);
});

test("a number that the query no longer has is not kept for the new chart", async ({ page }) => {
  const overrides = editPage();
  const { sent } = await open(page, overrides);
  await button(page, "New chart from a query").click();
  const dialog = page.getByRole("dialog", { name: "New chart" });
  await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
  await dialog.getByRole("button", { name: "Run" }).click();
  await dialog.getByLabel("Number", { exact: true }).selectOption("order_id");
  // Somebody saves it without that column; its next run is another statement.
  const sql = "SELECT customer, days_late FROM late";
  const columns = [
    { name: "customer", type: "string" },
    { name: "days_late", type: "int" },
  ];
  overrides[`GET ${WS}/saved-queries/${LATE}`] = {
    json: { ...held(9, { version: 1, title: "Late", sql }), id: LATE },
  };
  const next = { id: "st-less", compute: "bi", submitted_at: NOW, finished_at: NOW };
  overrides[`POST ${WS}/statements`] = { json: { ...next, state: "queued" } };
  overrides[`GET ${WS}/statements/st-less`] = { json: { ...next, state: "succeeded", row_count: 1 } };
  overrides[`GET ${WS}/statements/st-less/result`] = { json: { columns, rows: [["Orchard", 2]] } };
  await dialog.getByRole("button", { name: "Add" }).click();
  await dialog.getByRole("button", { name: "Run" }).click();
  await expect(dialog.getByRole("group", { name: /bar chart, 1 bar/ })).toBeVisible();
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(dialog).toHaveCount(0);
  await button(page, "Done").click();
  await expect.poll(() => sent.length).toBe(1);
  expect(sent[0]?.document.panels.at(-1)).toMatchObject({ viz: { type: "bar", x: "customer", y: ["days_late"] } });
});

test("a text is added with its heading", async ({ page }) => {
  const { sent } = await open(page);
  await button(page, "Add Text").click();
  const dialog = page.getByRole("dialog", { name: "New text" });
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(dialog.getByRole("alert")).toHaveText(["Give it a name.", "Write the text."]);
  await dialog.getByLabel("Name").fill("Read me");
  await dialog.getByLabel("Text").fill("Counted at **midnight**.");
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(page.getByRole("region", { name: "Read me", exact: true }).locator("strong")).toHaveText("midnight");
  await button(page, "Done").click();
  await expect.poll(() => sent.length).toBe(1);
  expect(sent[0]?.document.panels.at(-1)).toMatchObject({
    source: { type: "none" },
    viz: { type: "text", markdown: "Counted at **midnight**." },
  });
});

test("somebody else saved first: both changes are kept, and Done saves against theirs", async ({ page }) => {
  const overrides = editPage();
  const { sent } = await open(page, overrides);
  await button(page, "Remove: About").click();
  const theirs = DOCUMENT.panels.map((p) => (p.id === "orders" ? { ...p, title: "Paid orders" } : p));
  overrides[`PATCH ${ONE}`] = { status: 412, json: { error: { code: "PRECONDITION_FAILED", message: "stale" } } };
  overrides[`GET ${ONE}`] = { json: held(5, { ...DOCUMENT, panels: theirs }) };
  await button(page, "Done").click();
  await expect(page.getByRole("alert").filter({ hasText: "Somebody else saved this dashboard" })).toBeVisible();
  await expect(order(page).first()).toHaveText("Paid orders");
  await expect(order(page)).toHaveCount(6);
  delete overrides[`PATCH ${ONE}`];
  await button(page, "Done").click();
  await expect(page).toHaveURL(SALES_PAGE);
  expect(sent.at(-1)?.match).toMatch(/^"?5"?$/);
  expect(read(sent.at(-1)?.document)).not.toContain("about");
});

test("a chart somebody else added meanwhile is named when a new period replaces its own times", async ({ page }) => {
  const own = "sqry_01jf0b7c4de500000000000000";
  const list = (editPage()[`GET ${WS}/saved-queries`] as { json: { items: object[] } }).json.items;
  const at = { name: "time_from", type: "timestamp" };
  const sql = "SELECT * FROM late WHERE at >= :time_from";
  const empty = { panels: [], variables: [], time_range: null };
  const overrides: Overrides = {
    ...editPage(empty),
    [`GET ${WS}/saved-queries/${LATE}`]: {
      json: { ...held(1, { version: 1, title: "Late", sql, parameters: [at] }), id: LATE },
    },
    [`GET ${WS}/saved-queries`]: { json: { items: [...list, { ...list[0], id: own, name: "own_times" }] } },
    [`GET ${WS}/saved-queries/${own}`]: {
      json: {
        ...held(1, { version: 1, title: "Own", sql, parameters: [{ ...at, default: "2026-05-01T00:00:00Z" }] }),
        id: own,
      },
    },
  };
  const { sent } = await open(page, overrides);
  await button(page, "New chart from a query").click();
  const dialog = page.getByRole("dialog", { name: "New chart" });
  await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
  await dialog.getByRole("button", { name: "Run" }).click();
  await expect(dialog.getByRole("group", { name: /bar chart, 3 bars/ })).toBeVisible();
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(order(page)).toHaveCount(1);
  const source = { type: "saved_query", name: "own_times" };
  const theirs = { ...DOCUMENT.panels[0], id: "kept", title: "Orders since May", source };
  overrides[`PATCH ${ONE}`] = { status: 412, json: { error: { code: "PRECONDITION_FAILED", message: "stale" } } };
  overrides[`GET ${ONE}`] = { json: held(5, { ...DOCUMENT, ...empty, panels: [theirs] }) };
  await button(page, "Done").click();
  await expect(page.getByRole("alert").filter({ hasText: "Somebody else saved this dashboard" })).toContainText(
    "these show other rows with it than with their own times: Orders since May.",
  );
  await expect(order(page)).toHaveCount(2);
  delete overrides[`PATCH ${ONE}`];
  // It was named for other rows; now its query cannot take a period at all.
  const timed = overrides[`GET ${WS}/saved-queries/${own}`];
  overrides[`GET ${WS}/saved-queries/${own}`] = {
    json: {
      ...held(2, { version: 1, title: "Own", sql, parameters: [{ ...at, type: "string", default: "2026-05-01" }] }),
      id: own,
    },
  };
  const before = sent.length;
  await button(page, "Done").click();
  await expect(notYet(page)).toContainText(
    "Orders since May: a new chart brings a period, and this one cannot run with it",
  );
  expect(sent).toHaveLength(before);
  overrides[`GET ${WS}/saved-queries/${own}`] = timed ?? {};
  await button(page, "Done").click();
  await expect(page).toHaveURL(SALES_PAGE);
  expect(sent.at(-1)?.document).toMatchObject({ time_range: "last_7d" });
});

for (const [what, answer] of [
  ["the right to change it", { json: { ...held(5, DOCUMENT), privileges: ["READ"] } }],
  ["the dashboard", { status: 404, json: { error: { code: "not_found", message: "no" } } }],
] as const) {
  test(`a person who loses ${what} while changing keeps their changes on the page`, async ({ page }) => {
    const overrides = editPage();
    await open(page, overrides);
    await button(page, "Remove: About").click();
    overrides[`PATCH ${ONE}`] = { status: 412, json: { error: { code: "PRECONDITION_FAILED", message: "stale" } } };
    overrides[`GET ${ONE}`] = answer;
    const again = page.waitForResponse((r) => r.request().method() === "GET" && r.url().endsWith(ONE));
    await button(page, "Done").click();
    await again;
    await expect(page.getByRole("alert").first()).toBeVisible();
    await expect(button(page, "Done")).toBeVisible();
    await expect(order(page)).toHaveCount(6);
  });
}

test("a dashboard without a compute of its own runs on the one named default, and on no other", async ({ page }) => {
  const { stubs } = await open(page, editPage({ compute: null }));
  await button(page, "New chart from a query").click();
  const dialog = page.getByRole("dialog", { name: "New chart" });
  await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
  await dialog.getByRole("button", { name: "Run" }).click();
  await expect(dialog.getByRole("group", { name: /bar chart, 3 bars/ })).toBeVisible();
  const ran = stubs.sent.find((s) => s.path === `${WS}/statements` && s.request.method() === "POST");
  expect(ran?.request.postDataJSON()).toMatchObject({ compute: "default" });
});

test("without a compute named default a new chart says to choose one, and runs nothing", async ({ page }) => {
  const { stubs } = await open(page, {
    ...editPage({ compute: null }),
    [`GET ${WS}/computes`]: { json: { ...COMPUTES, items: COMPUTES.items.filter((c) => c.name !== "default") } },
  });
  await button(page, "New chart from a query").click();
  const dialog = page.getByRole("dialog", { name: "New chart" });
  await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
  await expect(dialog.getByRole("group", { name: "Preview" })).toContainText("Choose a compute to see rows here.");
  await expect(dialog.getByRole("button", { name: "Run" })).toBeDisabled();
  // Nor is a table added: only a run says whether its query changes data.
  for (const form of ["Table", "Bars"]) {
    await dialog.getByLabel("Show as").selectOption({ label: form });
    await dialog.getByRole("button", { name: "Add" }).click();
    await expect(dialog.getByRole("alert")).toContainText("This dashboard has no compute to run the query on.");
  }
  expect(stubs.sent.filter((s) => s.path === `${WS}/statements`)).toHaveLength(0);
});

test("a chart is not added before its query has been read", async ({ page }) => {
  await open(page);
  let answer = () => {};
  const held = new Promise<void>((done) => (answer = done));
  await page.route(`**${WS}/saved-queries/${LATE}`, async (route) => {
    await held;
    return route.fallback();
  });
  await button(page, "New chart from a query").click();
  const dialog = page.getByRole("dialog", { name: "New chart" });
  await dialog.getByLabel("Query").selectOption({ label: "Late orders by customer" });
  await dialog.getByLabel("Show as").selectOption({ label: "Table" });
  await dialog.getByRole("button", { name: "Run" }).click();
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(dialog.getByRole("alert")).toHaveText("The rows are still being read.");
  answer();
  await expect(dialog.getByRole("table")).toContainText("Lindqvist AB");
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(dialog).toHaveCount(0);
});

test("a full dashboard says why nothing more fits, and the window stays with what was typed", async ({ page }) => {
  const about = DOCUMENT.panels.find((p) => p.id === "about");
  const panels = Array.from({ length: 48 }, (_, i) => ({
    ...about,
    id: `p${i}`,
    title: `Text ${i}`,
    grid: { x: 0, y: i * 2, w: 12, h: 2 },
  }));
  await open(page, editPage({ panels }));
  await button(page, "Add Text").click();
  const dialog = page.getByRole("dialog", { name: "New text" });
  await dialog.getByLabel("Name").fill("Read me");
  await dialog.getByLabel("Text").fill("One more.");
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(dialog.getByRole("alert")).toContainText("at most 48 charts");
  await expect(dialog.getByLabel("Text")).toHaveValue("One more.");
  await expect(order(page)).toHaveCount(48);
});

test("a save that is refused says so and keeps the changes", async ({ page }) => {
  await open(page, {
    ...editPage(),
    [`PATCH ${ONE}`]: { status: 403, json: { error: { code: "PERMISSION_DENIED", message: "no" } } },
  });
  await button(page, "Remove: About").click();
  await button(page, "Done").click();
  await expect(page.getByRole("alert").filter({ hasText: "You cannot change this dashboard" })).toBeVisible();
  await expect(order(page)).toHaveCount(6);
});

test("leaving with unsaved changes asks first", async ({ page }) => {
  const { sent } = await open(page);
  await button(page, "Remove: About").click();
  const back = page.getByRole("main").getByRole("link", { name: "Dashboards", exact: true });
  await back.click();
  const ask = page.getByRole("dialog", { name: "Leave without saving?" });
  await ask.getByRole("button", { name: "Keep editing" }).click();
  await expect(page).toHaveURL(CHANGE);
  await expect(order(page)).toHaveCount(6);
  await back.click();
  await ask.getByRole("button", { name: "Leave without saving" }).click();
  await expect(page).toHaveURL("/w/acme/dashboards");
  expect(sent).toEqual([]);
});

test("a reader's address with the change mode shows the dashboard", async ({ page }) => {
  const reader = editPage();
  reader[`GET ${ONE}`] = { json: { ...held(3, DOCUMENT), privileges: ["READ"] } };
  await open(page, reader);
  await expect(page.getByRole("heading", { level: 1, name: "Sales" })).toBeVisible();
  await expect(button(page, "Done")).toHaveCount(0);
});

test("a phone arranges with the buttons, without a sideways scroll", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const { sent } = await open(page);
  await button(page, "Move later: Orders").click();
  await expect(order(page).first()).toHaveText("Revenue");
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
  await button(page, "Done").click();
  await expect.poll(() => sent.length).toBe(1);
});
