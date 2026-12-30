// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// "Save" and "Schedule" on the SQL page: a new query gets a name and opens as a saved query, its edits are saved over
// the version read, and a schedule makes a job of its text. The list beside the editor holds the saved queries.
import { expect, test, type Page, type Route } from "@playwright/test";
import { statement, statements, typeSql, WS, type Json } from "./sql-page";
import { NOW, stubApi } from "./stubs";

const NAME = "volume_by_symbol";
const TITLE = "Volume by symbol";
const SQL = "SELECT symbol, sum(quantity) AS volume\nFROM market.trades\nGROUP BY symbol";

const saved = (name: string, title: string, sql: string, version = 1): Json => ({
  id: `sqry_${name}`,
  name,
  title,
  version,
  created_at: NOW,
  updated_at: NOW,
  created_by: { id: "usr_asha", kind: "user", name: "Asha" },
  privileges: ["READ", "WRITE", "MANAGE"],
  document: { version: 1, title, sql },
});

/** The saved queries of the workspace, held by name; every write lands in the returned list. */
async function savedQueries(page: Page, held: Record<string, Json>) {
  const writes: { method: string; body: Json; ifMatch?: string }[] = [];
  const list = `${WS}/saved-queries`;
  await page.route(
    (url) => url.pathname.startsWith(list),
    async (route: Route) => {
      const req = route.request();
      const path = new URL(req.url()).pathname;
      const name = decodeURIComponent(path.slice(list.length + 1)).replace(/^sqry_/, "");
      if (req.method() === "GET") {
        if (path === list) return route.fulfill({ json: { items: Object.values(held) } });
        const one = held[name];
        if (!one)
          return route.fulfill({ status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } } });
        return route.fulfill({ json: one, headers: { ETag: `"${String(one.version)}"` } });
      }
      const body = req.postDataJSON() as Json;
      writes.push({ method: req.method(), body, ifMatch: (await req.allHeaders())["if-match"] });
      const document = body.document as { title: string; sql: string };
      const key = req.method() === "POST" ? String(body.name) : name;
      const next = saved(key, document.title, document.sql, Number(held[key]?.version ?? 0) + 1);
      held[key] = next;
      return route.fulfill({ status: req.method() === "POST" ? 201 : 200, json: next });
    },
  );
  return writes;
}

const heading = (page: Page) => page.getByRole("heading", { level: 1 });
const actions = (page: Page) => page.getByRole("toolbar", { name: "Query actions" });
const state = (page: Page) => page.locator(".sqlx-saved");

test("a new query is saved under a name, opens as that query and saves its edits", async ({ page }) => {
  await stubApi(page);
  await statements(page, {});
  const writes = await savedQueries(page, {});
  await page.goto("/w/acme/sql");
  await expect(heading(page)).toHaveText("New query");
  await expect(state(page)).toHaveText("Not saved");
  await typeSql(page, SQL);
  await actions(page).getByRole("button", { name: "Save", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("textbox", { name: "Name" }).fill(TITLE);
  await dialog.getByRole("button", { name: "Save", exact: true }).click();

  await expect(page).toHaveURL(new RegExp(`/w/acme/sql/query(:|%3A)${NAME}$`));
  await expect(heading(page)).toHaveText(TITLE);
  await expect(state(page)).toHaveText("Saved");
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toContainText("GROUP BY symbol");
  await expect(actions(page).getByRole("button", { name: "Save", exact: true })).toHaveCount(0);
  await expect(page.getByRole("link", { name: TITLE })).toHaveAttribute("aria-current", "page");
  expect(writes[0]?.body).toMatchObject({ name: NAME, document: { title: TITLE, sql: SQL } });

  await typeSql(page, "SELECT 2");
  await expect.poll(() => writes.length).toBe(2);
  expect(writes[1]).toMatchObject({ method: "PATCH", body: { document: { sql: "SELECT 2" } } });
  expect(writes[1]?.ifMatch).toContain("1");
  await expect(state(page)).toHaveText("Saved");
});

test("a saved query is scheduled: the job has its text and the page says when it runs", async ({ page }) => {
  const stubs = await stubApi(page, { [`POST ${WS}/jobs`]: { status: 201, json: { id: "job_1", name: NAME } } });
  await statements(page, {});
  await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await expect(heading(page)).toHaveText(TITLE);
  await actions(page).getByRole("button", { name: "Schedule" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByRole("textbox", { name: "Name" })).toHaveValue(NAME);
  await dialog.getByRole("button", { name: "Schedule" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(state(page)).toHaveText("Monday to Friday, 06:30");
  await expect(actions(page).getByRole("button", { name: "Schedule" })).toHaveCount(0);
  const sent = stubs.sent.find((s) => s.path === `${WS}/jobs` && s.method === "POST");
  expect(sent?.request.postData()).toContain("GROUP BY symbol");
});

const RESULT = {
  columns: [
    { name: "symbol", type: "string" },
    { name: "volume", type: "bigint" },
  ],
  rows: [
    ["AAPL", "1204331"],
    ["MSFT", "998120"],
    ["NVDA", "870045"],
    ["AMZN", "512900"],
    ["TSLA", "401266"],
  ],
};

for (const width of [390, 1440, 3440]) {
  for (const colorScheme of ["light", "dark"] as const) {
    test.describe(`${width} ${colorScheme}`, () => {
      test.use({ viewport: { width, height: 900 }, colorScheme });
      test("the result, its actions and Run are in sight", async ({ page }, info) => {
        const errors: string[] = [];
        page.on("console", (m) => {
          if (m.type() === "error" && !m.text().includes("404")) errors.push(m.text());
        });
        await stubApi(page);
        await statements(page, {
          state: () => statement("succeeded", { row_count: 5, elapsed_ms: 800 }),
          result: () => ({ json: RESULT }),
        });
        await savedQueries(page, {
          [NAME]: saved(NAME, TITLE, SQL),
          daily_revenue: saved("daily_revenue", "Daily revenue", "SELECT 1"),
        });
        await page.goto(`/w/acme/sql/query:${NAME}`);
        await expect(heading(page)).toHaveText(TITLE);
        const run = actions(page).getByRole("button", { name: "Run", exact: true });
        await run.click();
        await expect(page.getByText(/^5 rows in 800 ms/)).toBeVisible();
        await expect(page.getByRole("link", { name: "CSV" })).toBeInViewport();
        await expect(page.getByText("AAPL")).toBeInViewport();
        await expect(run).toBeInViewport();
        await expect(actions(page).getByRole("button", { name: "Schedule" })).toBeInViewport();
        expect(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth)).toBeLessThanOrEqual(0);
        await page.screenshot({ path: info.outputPath(`sql-${width}-${colorScheme}.png`) });
        expect(errors).toEqual([]);
      });
    });
  }
}
