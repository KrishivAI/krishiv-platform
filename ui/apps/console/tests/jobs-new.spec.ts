// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// "New job", a query: what happens with its rows, and a saved query in place of a typed one.
import { expect, test, type Page } from "@playwright/test";
import { CAPABILITIES_CREATE_JOB, job, JOBS, NOW, stubApi, WORKSPACES, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const WS = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const TABLE = "main.sales.daily_volume";
const SQL = "SELECT symbol, sum(quantity) AS volume\nFROM market.trades\nGROUP BY symbol";
const BY_DAY = "SELECT * FROM market.trades WHERE day = :day";

const query = (name: string, title: string, document: Record<string, unknown>) => ({
  id: `sqry_${name}`,
  name,
  title,
  version: 1,
  created_at: NOW,
  updated_at: NOW,
  created_by: { id: "usr_asha", kind: "user", name: "Asha" },
  privileges: ["READ"],
  document: { version: 1, title, ...document },
});
const VOLUME = query("volume_by_symbol", "Volume by symbol", { sql: SQL });
const TRADES = query("trades_of_day", "Trades of a day", { sql: BY_DAY, parameters: [{ name: "day" }] });

const SAVED: Overrides = {
  [`GET ${WS}/saved-queries`]: { json: { items: [VOLUME, TRADES] } },
  [`GET ${WS}/saved-queries?name=volume_by_symbol&page_size=1`]: { json: { items: [VOLUME] } },
  [`GET ${WS}/saved-queries?name=trades_of_day&page_size=1`]: { json: { items: [TRADES] } },
  [`GET ${WS}/saved-queries/sqry_volume_by_symbol`]: { json: VOLUME },
  [`GET ${WS}/saved-queries/sqry_trades_of_day`]: { json: TRADES },
};

async function open(page: Page, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const created = job("nightly_volume", []);
  const stubs = await stubApi(page, {
    [`GET ${WS}/jobs`]: { json: JOBS },
    [`GET ${WS}/me/capabilities`]: { json: CAPABILITIES_CREATE_JOB },
    [`POST ${WS}/jobs`]: { status: 201, json: created },
    [`GET ${WS}/jobs/job_nightly_volume`]: { json: created },
    [`GET ${WS}/lookup?name=${TABLE}&kind=table`]: {
      json: { items: [{ id: "tbl_1", kind: "table", full_name: TABLE }] },
    },
    [`GET ${WS}/lookup`]: { status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } } },
    ...overrides,
  });
  await page.goto("/w/acme/jobs?new=query");
  await stubs.settled();
  const dialog = page.getByRole("dialog", { name: "New job" });
  return {
    stubs,
    dialog,
    sql: dialog.getByRole("textbox", { name: "Query" }),
    name: dialog.getByRole("textbox", { name: "Name", exact: true }),
    table: dialog.getByRole("combobox", { name: "Table" }),
    from: dialog.getByRole("combobox", { name: "Start from" }),
    create: dialog.getByRole("button", { name: "Create" }),
    /** The statements of each job that was made. */
    made: () =>
      stubs.sent
        .filter((s) => s.method === "POST" && s.path === `${WS}/jobs`)
        .map((s) => {
          const sent = s.request.postDataJSON() as { definition: { tasks: { statements: string[] }[] } };
          return sent.definition.tasks.map((t) => t.statements);
        }),
  };
}

test("a query that gives rows fills a table that exists", async ({ page }) => {
  const { dialog, sql, name, table, from, create, made } = await open(page);
  // Nothing is saved to start from, and an empty text has no rows to ask about.
  await expect(from).toHaveCount(0);
  await expect(dialog.getByRole("radio")).toHaveCount(0);
  await sql.fill("INSERT INTO stats SELECT 1");
  await expect(dialog.getByRole("radio")).toHaveCount(0);

  await sql.fill("SELECT 1 AS n");
  await expect(dialog.getByRole("radio", { name: "Replace a table" })).toBeChecked();
  await name.fill("nightly_volume");
  await create.click();
  await expect(table).toBeFocused();
  await expect(table).toHaveAccessibleDescription(/Write the table's full name/);
  await table.fill("main.sales.gone");
  await create.click();
  await expect(table).toHaveAccessibleDescription(/There is no table with this name/);
  // The missing table is said at its field alone.
  await expect(dialog.getByRole("alert")).toHaveCount(0);
  expect(made()).toEqual([]);

  await dialog.getByText("Add to a table").click();
  await table.fill(TABLE);
  await create.click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_nightly_volume$/);
  expect(made()).toEqual([[[`INSERT INTO ${TABLE} BY NAME\nSELECT 1 AS n`]]]);
});

test("the tables offered are those of the workspace the window was opened in, when the name goes to another one", async ({
  page,
}) => {
  const [acme, beta] = WORKSPACES.items;
  const { stubs, sql, name, table, create, made } = await open(page, {
    [`GET /api/v1/w/${beta?.id}/jobs`]: { json: JOBS },
    [`GET /api/v1/w/${beta?.id}/me/capabilities`]: { json: CAPABILITIES_CREATE_JOB },
  });
  await sql.fill("SELECT 1 AS n");
  await name.fill("nightly_volume");
  // Acme is the other one now. The table that is not there makes the page forget the names it holds.
  const items = [
    { ...acme, name: "acme-old" },
    { ...beta, name: "acme" },
  ];
  let named = 0;
  await page.route(
    (url) => url.pathname === "/api/v1/org/workspaces",
    (route) => {
      named++;
      return route.fulfill({ json: { items } });
    },
  );
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
  await table.fill("main.sales.gone");
  await create.click();
  await expect(table).toHaveAccessibleDescription(/There is no table with this name/);
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await expect.poll(() => named).toBeGreaterThan(0);
  await table.fill(TABLE);
  const offers = () => stubs.sent.filter((s) => s.path.endsWith("/search") && s.request.url().includes("daily_volume"));
  await expect.poll(() => offers().length).toBeGreaterThan(0);
  expect(new Set(offers().map((s) => s.path))).toEqual(new Set([`${WS}/search`]));
  await create.click();
  await expect.poll(() => made().length).toBe(1);
});

test("a query that only checks needs no table", async ({ page }) => {
  const { dialog, sql, name, table, create, made } = await open(page);
  await sql.fill("SELECT 1 AS n");
  await name.fill("nightly_volume");
  // By keyboard: the arrows choose.
  await dialog.getByRole("radio", { name: "Replace a table" }).focus();
  await page.keyboard.press("ArrowUp");
  await expect(dialog.getByRole("radio", { name: "Only check" })).toBeChecked();
  await expect(table).toHaveCount(0);
  await create.click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_nightly_volume$/);
  expect(made()).toEqual([[[expect.stringMatching(/raise_error[\s\S]*SELECT 1 AS n/)]]]);
});

test("a saved query is shown as it is saved and named after it; what was typed comes back", async ({ page }) => {
  const { sql, name, table, from, create, made } = await open(page, SAVED);
  await sql.fill("SELECT 2");
  await from.selectOption("Volume by symbol");
  await expect(sql).toHaveValue(SQL);
  await expect(sql).toHaveAttribute("readonly", "");
  await expect(sql).toHaveAccessibleDescription(/Later changes to the saved query do not change the job/);
  await expect(name).toHaveValue("volume_by_symbol");

  await from.selectOption("A new query");
  await expect(sql).toHaveValue("SELECT 2");
  await expect(sql).toBeEditable();
  await expect(name).toHaveValue("");

  // A name of one's own stays.
  await name.fill("nightly_volume");
  await from.selectOption("Volume by symbol");
  await expect(name).toHaveValue("nightly_volume");
  await table.fill(TABLE);
  await create.click();
  await expect(page).toHaveURL(/\/w\/acme\/jobs\/job_nightly_volume$/);
  expect(made()).toEqual([[[`INSERT OVERWRITE ${TABLE} BY NAME\n${SQL}`]]]);
});

test("a saved query that asks for values, or cannot be read, makes no job", async ({ page }) => {
  const { sql, table, from, create, made } = await open(page, {
    ...SAVED,
    [`GET ${WS}/saved-queries/sqry_volume_by_symbol`]: {
      status: 403,
      json: { error: { code: "KRISHIV_FORBIDDEN", message: "no" } },
    },
  });
  await from.selectOption("Trades of a day");
  await expect(sql).toHaveValue(BY_DAY);
  await table.fill(TABLE);
  await create.click();
  await expect(sql).toHaveAccessibleDescription(/^This query asks for values \(day\)/);
  await from.selectOption("Volume by symbol");
  await expect(sql).toHaveAccessibleDescription(/^The query could not be read/);
  await create.click();
  expect(made()).toEqual([]);
});

test("closing with a saved query chosen asks first", async ({ page }) => {
  const { dialog, from } = await open(page, SAVED);
  await from.selectOption("Volume by symbol");
  await page.keyboard.press("Escape");
  const ask = page.getByRole("dialog", { name: "Leave without saving?" });
  await ask.getByRole("button", { name: "Stay" }).click();
  await expect(from).toHaveValue("volume_by_symbol");
  await page.keyboard.press("Escape");
  await ask.getByRole("button", { name: "Leave" }).click();
  await expect(dialog).toHaveCount(0);
});

for (const colorScheme of ["light", "dark"] as const)
  for (const width of [390, 1440, 3440])
    test.describe(`${width} px, ${colorScheme}`, () => {
      test.use({ viewport: { width, height: width === 390 ? 844 : 1000 }, colorScheme });
      test("the window with a saved query fits", async ({ page }, info) => {
        const { dialog, from, table } = await open(page, SAVED);
        await from.selectOption("Volume by symbol");
        await table.fill(TABLE);
        await page.screenshot({ path: info.outputPath(`new-query-${width}-${colorScheme}.png`) });
        if (width === 1440) await fitsEverywhere(page, dialog, { modal: true });
      });
    });
