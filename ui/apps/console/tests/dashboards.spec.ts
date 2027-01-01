// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// DB2-1: the list of dashboards and the view page: every form of panel, a broken panel beside working ones, no compute
// to run on, the phone's order, the choices in the address, and a chart read with the keyboard.
import { expect, test, type Page } from "@playwright/test";
import { ALERTS, alertPages } from "./alerts-stubs";
import { NOT_LOADED, refuseChunkWith } from "./chunks";
import { BROKEN, DASHBOARDS, DOCUMENT, MINE, panelState, SALES, SALES_PAGE, salesPage, WS } from "./dashboards-stubs";
import { CAPABILITIES, NOW, stubApi, type Overrides } from "./stubs";

const RUN = `${WS}/dashboards/${SALES}:run`;

async function open(page: Page, path: string, overrides: Overrides = salesPage()) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  const runs = () => stubs.sent.filter((s) => s.path === RUN).map((s) => s.request.postDataJSON() as unknown);
  return { stubs, runs };
}
const tile = (page: Page, name: string) => page.getByRole("region", { name, exact: true });
const rowsOf = (page: Page) => page.getByRole("list", { name: "Dashboards" }).getByRole("listitem");
const period = (page: Page) => page.getByRole("combobox", { name: "Period" });
/** Presses an item of the "…" menu of the page or of a panel. */
async function choose(page: Page, of: string, item: string) {
  await page.getByRole("button", { name: `More actions: ${of}`, exact: true }).click();
  await page.getByRole("menuitem", { name: item }).click();
}
const filters = (page: Page) => page.getByRole("group", { name: "Choose what the dashboard shows" });

test("the menu opens the list, and the list a dashboard", async ({ page }) => {
  await open(page, "/w/acme");
  await page.getByRole("navigation").getByRole("link", { name: "Dashboards" }).click();
  await expect(page.getByRole("heading", { level: 1, name: "Dashboards" })).toBeVisible();
  const rows = rowsOf(page);
  await expect(rows).toHaveText([/^\s*Sales\s*Changed .*Meera Shah$/, /^\s*Nightly load\s*Changed .*You$/]);
  await rows.getByRole("link", { name: "Sales" }).click();
  await expect(page).toHaveURL(SALES_PAGE);
  await expect(page.getByRole("heading", { level: 1, name: "Sales" })).toBeVisible();
});

test("the table's code does not load: the page stays, and a reload brings the list", async ({ page }) => {
  // Every list page has its table through the same `LazyTable.svelte`.
  const chunks = await refuseChunkWith(page, "k-table-bar");
  await open(page, "/w/acme/alerts", alertPages());
  await expect(page.getByRole("heading", NOT_LOADED)).toBeVisible();
  expect(chunks.refused).toBeGreaterThan(0);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Activity");
  chunks.failing = false;
  await page.getByRole("button", { name: "Reload", exact: true }).click();
  await expect(page.getByRole("region", { name: "List of alerts" }).locator("tbody tr")).toHaveCount(ALERTS.length);
  await expect(page.getByRole("heading", NOT_LOADED)).toHaveCount(0);
});

test("the list keeps only the caller's own, and says when there are none", async ({ page }) => {
  const { stubs } = await open(page, "/w/acme/dashboards", {
    ...salesPage(),
    [`GET ${WS}/dashboards`]: { json: { items: [] } },
  });
  await expect(page.getByText("No dashboards yet")).toBeVisible();
  await page.goto("/w/acme/dashboards?owner=me");
  await expect(page.getByText("You have no dashboards")).toBeVisible();
  const last = stubs.sent.filter((s) => s.path === `${WS}/dashboards`).at(-1);
  expect(new URL(last?.request.url() ?? "").searchParams.get("created_by")).toBe("me");
  await page.getByRole("button", { name: "Show all" }).click();
  await expect(page).toHaveURL("/w/acme/dashboards");
});

test("only a person who may create dashboards is offered one", async ({ page }) => {
  const pages = [...CAPABILITIES.pages, "dashboards"];
  const verbs = { ...CAPABILITIES.verbs, dashboard: [] };
  await open(page, "/w/acme/dashboards", {
    ...salesPage(),
    [`GET ${WS}/me/capabilities`]: { json: { ...CAPABILITIES, verbs, pages } },
  });
  await expect(page.getByRole("link", { name: "Sales" })).toBeVisible();
  await expect(page.getByRole("main").getByRole("button", { name: /^New/ })).toHaveCount(0);
});

test("finding looks through the pages that are not shown yet, and says when nothing matches", async ({ page }) => {
  await open(page, "/w/acme/dashboards", {
    ...salesPage(),
    [`GET ${WS}/dashboards`]: { json: { items: [DASHBOARDS.items[0]], next_page_token: "t2" } },
  });
  await page.route(`**${WS}/dashboards?*page_token=t2*`, (route) => route.fulfill({ json: { items: [MINE] } }));
  await expect(rowsOf(page)).toHaveCount(1);
  const find = page.getByRole("searchbox", { name: "Find a dashboard" });
  await find.fill("night");
  await expect(rowsOf(page)).toHaveText([/Nightly load/]);
  await find.fill("nothing like it");
  await expect(page.getByText("No dashboard matches")).toBeVisible();
  await find.fill("");
  await expect(rowsOf(page)).toHaveCount(2);
});

test("a longer list goes on from its token", async ({ page }) => {
  await open(page, "/w/acme/dashboards", {
    ...salesPage(),
    [`GET ${WS}/dashboards`]: { json: { items: [DASHBOARDS.items[0]], next_page_token: "t2" } },
  });
  await expect(rowsOf(page)).toHaveCount(1);
  await page.route(`**${WS}/dashboards?*page_token=t2*`, (route) => route.fulfill({ json: { items: [MINE] } }));
  await page.getByRole("button", { name: "Show more" }).click();
  await expect(page.getByRole("link", { name: "Nightly load" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Show more" })).toHaveCount(0);
});

test("every form of panel shows its rows, and a broken one fails alone", async ({ page }) => {
  const { runs } = await open(page, SALES_PAGE);
  await expect(page.getByText("Runs as you on bi.")).toBeVisible();
  await expect(tile(page, "Orders")).toContainText("1,284");
  await expect(tile(page, "Orders")).toContainText("Up 9.7% vs previous period");
  await expect(tile(page, "Revenue")).toContainText("Down 7.2% vs previous period");
  await expect(tile(page, "About").locator("strong")).toHaveText("paid");
  await expect(tile(page, "Orders by day").locator("path.line")).toHaveCount(2);
  await expect(tile(page, "Revenue by region")).toContainText("United States");
  await expect(tile(page, "Late orders").getByRole("cell", { name: "Lindqvist AB" })).toBeVisible();

  const margin = tile(page, "Margin");
  await expect(margin).toContainText("This chart failed");
  await expect(margin).toContainText(BROKEN.message);
  await expect(margin).toContainText(BROKEN.class);
  // A run answers with statements, and a query's page reads by the engine's query: there is no way to it from here.
  await expect(margin.getByRole("link")).toHaveCount(0);
  await expect(tile(page, "About").getByRole("link")).toHaveCount(0);
  expect(runs()).toEqual([{ version: 3, variables: {} }]);
});

test("a panel the caller may not read says so without the engine's text", async ({ page }) => {
  await open(page, SALES_PAGE, {
    ...salesPage(),
    ...panelState("margin", {
      state: "failed",
      error: { class: "INSUFFICIENT_PRIVILEGES", message: "asha.hidden.payroll" },
    }),
    ...panelState("late", { state: "cancelled" }),
  });
  await expect(tile(page, "Margin")).toContainText("Not available to you");
  await expect(tile(page, "Margin")).not.toContainText("payroll");
  await expect(tile(page, "Late orders")).toContainText("Its query was cancelled.");
  await expect(tile(page, "Orders")).toContainText("1,284");
});

test("a panel that never started, one whose column is gone, and one whose result is", async ({ page }) => {
  const overrides = salesPage({
    panels: DOCUMENT.panels.map((p) => (p.id === "orders" ? { ...p, viz: { type: "number", value: "gone" } } : p)),
  });
  await open(page, SALES_PAGE, {
    ...overrides,
    [`POST ${RUN}`]: {
      json: {
        version: 3,
        panels: [
          { panel: "orders", statement_id: "st-orders" },
          { panel: "late", statement_id: "st-late" },
          { panel: "margin", error_class: "KRISHIV_SAVED_QUERY_REFERENCE_NOT_FOUND", error_message: "no query" },
        ],
      },
    },
    [`GET ${WS}/statements/st-late/result`]: {
      status: 410,
      json: { error: { code: "result_expired", message: "gone", support_id: "s" } },
    },
  });
  await expect(tile(page, "Orders")).toContainText('The query has no column "gone" any more.');
  await expect(tile(page, "Late orders")).toContainText("Its result is no longer kept.");
  await expect(tile(page, "Margin")).toContainText("The saved query is missing");
});

for (const [name, status, error] of [
  ["one the caller may not use", 403, { code: "forbidden" }],
  ["an absent or hidden one", 404, { code: "not_found", class: "KRISHIV_COMPUTE_NOT_FOUND" }],
] as const) {
  test(`without a compute to run on, the page says whom to ask: ${name}`, async ({ page }) => {
    await open(page, SALES_PAGE, {
      ...salesPage(),
      [`POST ${RUN}`]: { status, json: { error: { ...error, message: "no", support_id: "s" } } },
    });
    await expect(page.getByText("You cannot use this dashboard's compute")).toBeVisible();
    await expect(page.getByText("Ask the owner to share a compute with you", { exact: false })).toBeVisible();
    await expect(tile(page, "Orders")).toHaveCount(0);
  });
}

test("no such dashboard", async ({ page }) => {
  await open(page, "/w/acme/dashboards/dsh_none", {
    ...salesPage(),
    [`GET ${WS}/dashboards/dsh_none`]: {
      status: 404,
      json: { error: { code: "not_found", message: "no", support_id: "s" } },
    },
  });
  await expect(page.getByRole("heading", { level: 1, name: "No such dashboard" })).toBeVisible();
  await page.getByRole("link", { name: "All dashboards" }).click();
  await expect(page).toHaveURL("/w/acme/dashboards");
});

test("the choices are in the address and go to the run", async ({ page }) => {
  const { runs } = await open(page, `${SALES_PAGE}?v.region=EU&v.region2=x&range=nonsense`);
  await expect(tile(page, "Orders")).toContainText("1,284");
  await expect(filters(page).getByRole("combobox", { name: "Region" })).toHaveValue("EU");
  expect(runs().at(-1)).toEqual({ version: 3, variables: { region: "EU" } });

  await period(page).selectOption({ label: "Last 24 h" });
  await expect(page).toHaveURL(/range=last_24h/);
  await expect(period(page)).toHaveValue("last_24h");
  await expect.poll(() => runs().at(-1)).toEqual({ version: 3, variables: { region: "EU" }, time_range: "last_24h" });

  await filters(page).getByRole("combobox", { name: "Region" }).selectOption("All");
  await filters(page).getByRole("textbox", { name: "Shop" }).fill("Köln 1");
  await filters(page).getByRole("textbox", { name: "Shop" }).press("Enter");
  await expect.poll(() => runs().at(-1)).toEqual({ version: 3, variables: { shop: "Köln 1" }, time_range: "last_24h" });

  await period(page).selectOption({ label: "Last 7 days" });
  await expect(page).toHaveURL(/\?v\.shop=K%C3%B6ln(\+|%20)1$/);
});

test("a chart whose query does not read the period says so, and none does on a dashboard without one", async ({
  page,
}) => {
  const note = "The period does not change this chart.";
  const saved = "sqry_01jf0rev00000000000000000";
  const panels = DOCUMENT.panels.map((p) =>
    p.id === "revenue"
      ? { ...p, source: { type: "saved_query", name: "revenue" } }
      : p.id === "orders"
        ? { ...p, source: { type: "saved_query", name: "gone" } }
        : p,
  );
  const reads = {
    [`GET ${WS}/saved-queries`]: { json: { items: [{ id: saved, name: "revenue" }] } },
    [`GET ${WS}/saved-queries/${saved}`]: {
      json: { id: saved, name: "revenue", document: { version: 1, title: "Revenue", sql: "SELECT sum(x) FROM t" } },
    },
  };
  await open(page, SALES_PAGE, { ...salesPage({ panels }), ...reads });
  await expect(tile(page, "Late orders")).toContainText(note);
  await expect(tile(page, "Revenue")).toContainText(note);
  // One that reads it, and one whose query the caller cannot see.
  await expect(tile(page, "Orders by day").getByRole("group", { name: /line chart/ })).toBeVisible();
  await expect(tile(page, "Orders by day")).not.toContainText(note);
  await expect(tile(page, "Orders")).toContainText("1,284");
  await expect(tile(page, "Orders")).not.toContainText(note);

  await open(page, SALES_PAGE, salesPage({ time_range: null }));
  await expect(tile(page, "Late orders")).toContainText("Brook & Co");
  await expect(page.getByText(note)).toHaveCount(0);
});

test("a chart whose query reads the period since it was changed no longer says that it does not", async ({ page }) => {
  const note = "The period does not change this chart.";
  const saved = "sqry_01jf0rev00000000000000000";
  const source = { type: "saved_query", name: "revenue" };
  const panels = DOCUMENT.panels.map((p) => (p.id === "revenue" ? { ...p, source } : p));
  const query = (sql: string) => ({
    json: { id: saved, name: "revenue", version: 1, document: { version: 1, title: "Revenue", sql } },
  });
  const overrides = {
    ...salesPage({ panels }),
    [`GET ${WS}/saved-queries`]: { json: { items: [{ id: saved, name: "revenue" }] } },
    [`GET ${WS}/saved-queries/${saved}`]: query("SELECT sum(x) FROM t"),
  };
  await open(page, SALES_PAGE, overrides);
  await expect(tile(page, "Revenue")).toContainText(note);
  overrides[`GET ${WS}/saved-queries/${saved}`] = query("SELECT sum(x) FROM t WHERE at >= :time_from");
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
  await choose(page, "Sales", "Refresh");
  await expect(tile(page, "Revenue")).not.toContainText(note);
  await expect(tile(page, "Late orders")).toContainText(note);
});

test("a custom range needs its end after its start", async ({ page }) => {
  const { runs } = await open(page, SALES_PAGE);
  await period(page).selectOption({ label: "Custom…" });
  // Until another one is applied, the period in force stays the one shown.
  await expect(period(page)).toHaveValue("last_7d");
  const apply = page.getByRole("button", { name: "Apply" });
  await page.getByLabel("From").fill("2026-11-02T00:00");
  await page.getByLabel("To", { exact: true }).fill("2026-11-01T00:00");
  await expect(page.getByRole("alert")).toHaveText("The end must be after the start.");
  await apply.click();
  await expect(page.getByRole("dialog")).toBeVisible();
  expect(runs()).toHaveLength(1);
  await page.getByLabel("To", { exact: true }).fill("2026-11-03T00:00");
  await apply.click();
  await expect(page).toHaveURL(/range=2026-11-0/);
  await expect
    .poll(() => runs().at(-1))
    .toMatchObject({ time_range: expect.stringMatching(/^2026-11-0.*\/2026-11-0/) });
});

test("Refresh runs the panels again", async ({ page }) => {
  const { stubs, runs } = await open(page, SALES_PAGE);
  await expect(tile(page, "Orders")).toContainText("1,284");
  await choose(page, "Sales", "Refresh");
  await expect.poll(() => runs().length).toBe(2);
  // Each run has a key of its own.
  const keys = stubs.sent.filter((s) => s.path === RUN).map((s) => s.request.headers()["idempotency-key"]);
  expect(new Set(keys).size).toBe(2);
  for (const key of keys) expect(key).toMatch(/^[0-9a-f-]{36}$/);
});

test("the arrow keys read a chart, and its rows are a table away", async ({ page }) => {
  await open(page, SALES_PAGE);
  const panel = tile(page, "Orders by day");
  const chart = panel.getByRole("group", { name: /^Orders by day: line chart, 7 points/ });
  await chart.focus();
  await page.keyboard.press("End");
  await expect(chart.locator("[aria-live]")).toHaveText(/28.*eu 139.*us 88/);
  for (let i = 0; i < 3; i++) await page.keyboard.press("ArrowLeft");
  await expect(chart.locator("[aria-live]")).toHaveText(/25.*eu 127.*us No value/);
  await page.keyboard.press("Escape");
  await expect(chart.locator("[aria-live]")).toHaveText("");

  await choose(page, "Orders by day", "Show as a table");
  await expect(panel.getByRole("cell", { name: "142" })).toBeVisible();
  await choose(page, "Orders by day", "Show as a chart");
  await expect(chart).toBeVisible();

  const bars = tile(page, "Revenue by region").getByRole("group", { name: /bar chart, 4 bars/ });
  await bars.focus();
  await page.keyboard.press("Home");
  await expect(bars.locator("[aria-live]")).toHaveText(/Germany.*18,400/);
});

test("a newer version that cannot be read is said, and Refresh reads it again", async ({ page }) => {
  const overrides = salesPage();
  const object = overrides[`GET ${WS}/dashboards/${SALES}`] as { json: { version: number } };
  const run = overrides[`POST ${RUN}`] as { json: object };
  const newer = { ...object.json, version: object.json.version + 1 };
  overrides[`GET ${WS}/dashboards/${SALES}`] = [
    object,
    { status: 500, json: { error: { code: "INTERNAL", message: "no" } } },
  ];
  overrides[`POST ${RUN}`] = { status: 412, json: { error: { code: "stale_version", message: "it changed" } } };
  const { stubs } = await open(page, SALES_PAGE, overrides);
  const failed = page.getByRole("main").getByRole("alert");
  await expect(failed).toBeVisible({ timeout: 15_000 });
  // The page's read, then the second one with its two more tries: it does not ask without end.
  expect(stubs.sent.filter((s) => s.path === `${WS}/dashboards/${SALES}`)).toHaveLength(4);
  await expect(tile(page, "Orders")).toHaveCount(0);
  overrides[`GET ${WS}/dashboards/${SALES}`] = { json: newer };
  overrides[`POST ${RUN}`] = { json: { ...run.json, version: newer.version } };
  await choose(page, "Sales", "Refresh");
  await expect(tile(page, "Orders")).toContainText("1,284");
  await expect(failed).toHaveCount(0);
});

test("a dashboard saved between its read and its run is read again and run as it is now", async ({ page }) => {
  const overrides = salesPage();
  const object = overrides[`GET ${WS}/dashboards/${SALES}`] as { json: { version: number } };
  const run = overrides[`POST ${RUN}`] as { json: object };
  const version = object.json.version + 1;
  overrides[`GET ${WS}/dashboards/${SALES}`] = [object, { json: { ...object.json, version } }];
  overrides[`POST ${RUN}`] = [
    { status: 412, json: { error: { code: "stale_version", message: "it changed" } } },
    { json: { ...run.json, version } },
  ];
  const { stubs } = await open(page, SALES_PAGE, overrides);
  await expect(tile(page, "Orders")).toContainText("1,284");
  await expect(page.getByRole("main").getByRole("alert")).toHaveCount(0);
  const runs = stubs.sent.filter((s) => s.path === RUN).map((s) => s.request.postDataJSON() as object);
  expect(runs).toMatchObject([{ version: version - 1 }, { version }]);
});

for (const mode of ["", "?change=1"])
  test(`a panel stays where it was put${mode && ", while they are arranged too"}`, async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    const cells: Record<string, object> = {
      orders: { x: 0, y: 0, w: 6, h: 4 },
      revenue: { x: 0, y: 4, w: 6, h: 4 },
      late: { x: 6, y: 8, w: 6, h: 5 },
    };
    const panels = DOCUMENT.panels.filter((p) => cells[p.id]).map((p) => ({ ...p, grid: cells[p.id] }));
    await open(page, SALES_PAGE + mode, salesPage({ panels }));
    await expect(tile(page, "Orders")).toContainText("1,284");
    const box = async (name: string) => (await tile(page, name).boundingBox()) ?? { x: 0, y: 0, width: 0, height: 0 };
    const [orders, revenue, late] = [await box("Orders"), await box("Revenue"), await box("Late orders")];
    expect(revenue.x).toBe(orders.x);
    expect(revenue.y).toBeGreaterThanOrEqual(orders.y + orders.height);
    expect(late.x).toBeGreaterThanOrEqual(orders.x + orders.width);
    expect(late.y).toBeGreaterThanOrEqual(revenue.y + revenue.height);
  });

test("on a phone the panels stack in the order the editor has", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const last = DOCUMENT.panels.map((p) => (p.id === "revenue" ? { ...p, grid: { x: 0, y: 20, w: 3, h: 2 } } : p));
  await open(page, SALES_PAGE, salesPage({ panels: last }));
  await expect(tile(page, "Orders")).toContainText("1,284");
  await expect(page.locator(".db-panel h2")).toHaveText([
    "Orders",
    "About",
    "Orders by day",
    "Revenue by region",
    "Late orders",
    "Margin",
    "Revenue",
  ]);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
});

test("on a phone the filters are behind one button that counts them, in one row with the period", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const { runs } = await open(page, SALES_PAGE);
  await expect(filters(page)).toBeHidden();
  const button = page.getByRole("button", { name: "Filters" });
  const more = page.getByRole("button", { name: "More actions: Sales" });
  const middle = async (l: typeof more) => {
    const box = await l.boundingBox();
    return box ? Math.round(box.y + box.height / 2) : NaN;
  };
  expect(await middle(button)).toBe(await middle(more));
  expect(await middle(period(page))).toBe(await middle(more));
  await button.click();
  await filters(page).getByRole("combobox", { name: "Region" }).selectOption("EU");
  await expect(button).toHaveText("Filters (1)");
  await expect.poll(() => runs().at(-1)).toEqual({ version: 3, variables: { region: "EU" } });
  await button.click();
  await expect(filters(page)).toBeHidden();
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
  // Changing it moved into the menu, and keeps what is chosen.
  await choose(page, "Sales", "Change");
  await expect(page).toHaveURL(/v\.region=EU&change=1$/);
});

test("a dashboard with nothing on it runs nothing", async ({ page }) => {
  const { runs } = await open(page, SALES_PAGE, salesPage({ panels: [], variables: [], time_range: null }));
  await expect(page.getByText("Nothing on it yet")).toBeVisible();
  await page.getByRole("button", { name: "More actions: Sales" }).click();
  await expect(page.getByRole("menuitem", { name: "History" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "Refresh" })).toHaveCount(0);
  expect(runs()).toEqual([]);
});
