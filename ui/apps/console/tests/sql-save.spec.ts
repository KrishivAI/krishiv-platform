// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// "Save" and "Schedule" on the SQL page: a new query gets a name and opens as a saved query, its edits are saved over
// the version read, and a schedule makes a job of its text. The list beside the editor holds the saved queries.
import { expect, test, type Page, type Route } from "@playwright/test";
import { editPage, SALES_PAGE } from "./dashboards-stubs";
import { gate, statement, statements, typeSql, WS, type Json } from "./sql-page";
import {
  CAPABILITIES,
  CAPABILITIES_CREATE_JOB,
  COMPUTES,
  followLink,
  MAY_CREATE_JOB,
  ME,
  NOW,
  queryRow,
  stubApi as stub,
  WORKSPACES,
  type Overrides,
} from "./stubs";

/** A person who may create jobs, where a test says nothing else. The object stays the test's own, to change later. */
const stubApi = (page: Page, overrides: Overrides = {}) =>
  stub(page, Object.assign(overrides, { ...MAY_CREATE_JOB, ...overrides }));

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

/**
 * The saved queries of the workspace, held by name; every write lands in the returned list. A new one is answered once
 * `until` settles.
 */
async function savedQueries(page: Page, held: Record<string, Json>, until?: Promise<void>) {
  const writes: { method: string; body: Json; ifMatch?: string }[] = [];
  const list = `${WS}/saved-queries`;
  await page.route(
    (url) => url.pathname.startsWith(list),
    async (route: Route) => {
      const req = route.request();
      const path = new URL(req.url()).pathname;
      const id = decodeURIComponent(path.slice(list.length + 1));
      const name = Object.keys(held).find((key) => held[key]?.id === id) ?? id;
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
      if (req.method() === "POST") {
        await until;
        if (held[key])
          return route.fulfill({
            status: 409,
            json: { error: { code: "conflict", class: "KRISHIV_OBJECT_NAME_TAKEN", message: "taken" } },
          });
      }
      const next = { ...saved(key, document.title, document.sql, Number(held[key]?.version ?? 0) + 1), document };
      held[key] = next;
      return route.fulfill({ status: req.method() === "POST" ? 201 : 200, json: next });
    },
  );
  return writes;
}

const TABLE = "main.sales.daily_volume";
/** The server's side of a schedule: the table is there, any other name is not, and the job reads back as made. */
const SCHEDULING: Overrides = {
  [`POST ${WS}/jobs`]: { status: 201, json: { id: "job_1", name: NAME } },
  [`GET ${WS}/jobs/job_1`]: {
    json: {
      id: "job_1",
      name: NAME,
      paused: false,
      definition: { triggers: [{ kind: "cron", expression: "30 6 * * 1-5", time_zone: "UTC" }] },
    },
  },
  [`GET ${WS}/lookup?name=${TABLE}&kind=table`]: {
    json: { items: [{ id: "tbl_1", kind: "table", full_name: TABLE }] },
  },
  [`GET ${WS}/lookup`]: { status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } } },
  // Monday 30 November to Friday, as the window's own schedule says it.
  [`GET ${WS}/jobs/fires/preview`]: {
    json: {
      items: ["2026-11-30", "2026-12-01", "2026-12-02", "2026-12-03", "2026-12-04"].map((d) => ({
        fire_time: `${d}T06:30:00Z`,
        local_time: "",
        dst: "none",
      })),
    },
  },
};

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

/** Presses Save for the new query, and leaves its answer on the way. */
async function sendSave(page: Page, writes: unknown[]) {
  await typeSql(page, SQL);
  await actions(page).getByRole("button", { name: "Save", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("textbox", { name: "Name" }).fill(TITLE);
  await dialog.getByRole("button", { name: "Save", exact: true }).click();
  // A name that is taken is sent again at once, with a number.
  await expect.poll(() => writes.length).toBeGreaterThan(0);
  return dialog;
}

test("a save whose window was cancelled does not take what was typed since", async ({ page }) => {
  await stubApi(page);
  await statements(page, {});
  const { held, open: answer } = gate();
  const writes = await savedQueries(page, {}, held);
  await page.goto("/w/acme/sql");
  await expect(heading(page)).toHaveText("New query");
  const dialog = await sendSave(page, writes);
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(dialog).toHaveCount(0);
  await typeSql(page, "SELECT 'typed since'");
  answer();
  await expect(page.getByRole("link", { name: TITLE })).toBeVisible();
  await expect(heading(page)).toHaveText("New query");
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toContainText("typed since");
  await expect(page).toHaveURL(/\/w\/acme\/sql$/);
});

test("a save answered while another query shows leaves that one open", async ({ page }) => {
  await stubApi(page);
  await statements(page, {});
  const { held, open: answer } = gate();
  const writes = await savedQueries(page, { other: saved("other", "Other", "SELECT 'other'") }, held);
  await page.goto("/w/acme/sql");
  await expect(heading(page)).toHaveText("New query");
  const dialog = await sendSave(page, writes);
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await page.getByRole("link", { name: "Other" }).click();
  await expect(heading(page)).toHaveText("Other");
  answer();
  await expect(page.getByRole("link", { name: TITLE })).toBeVisible();
  await expect(heading(page)).toHaveText("Other");
  // The new query still has its text.
  await followLink(page, "/w/acme/sql");
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toContainText("GROUP BY symbol");
});

test("a download is named after the query it came from, not after the open one", async ({ page }) => {
  const past = queryRow({ query_id: "q_past", state: "finished", statement_text: "SELECT 7", statement_id: "st-1" });
  await stubApi(page, { [`GET ${WS}/queries`]: { json: { items: [past], next_page_token: null } } });
  await statements(page, {});
  await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await expect(heading(page)).toHaveText(TITLE);
  await actions(page).getByRole("button", { name: "Run", exact: true }).click();
  const csv = page.getByRole("link", { name: "CSV", exact: true });
  await expect(csv).toHaveAttribute("download", `${TITLE}.csv`);
  // Another query is opened: the panel still has this one's rows.
  await followLink(page, "/w/acme/sql");
  await expect(heading(page)).toHaveText("New query");
  await expect(csv).toHaveAttribute("download", `${TITLE}.csv`);
  await page.getByRole("button", { name: "More actions: New query" }).click();
  await page.getByRole("menuitem", { name: "History" }).click();
  await page.getByRole("complementary", { name: "History" }).getByRole("button", { name: "SELECT 7" }).click();
  await expect(csv).toHaveAttribute("download", "result.csv");
});

test("a name that is taken gets a number", async ({ page }) => {
  await stubApi(page);
  await statements(page, {});
  const writes = await savedQueries(page, { [NAME]: saved(NAME, "An older one", "SELECT 1") });
  await page.goto("/w/acme/sql");
  await expect(heading(page)).toHaveText("New query");
  await sendSave(page, writes);
  await expect(page).toHaveURL(new RegExp(`/w/acme/sql/query(:|%3A)${NAME}_2$`));
});

test("notebooks of My files open by their file id; query files are not listed while they cannot be opened", async ({
  page,
}) => {
  const file = (path: string, file_id: string) => ({ path, file_id, size: 10, version: "v", modified_at: NOW });
  await stubApi(page, {
    [`GET ${WS}/lookup?name=me.files&kind=volume`]: {
      json: { items: [{ id: "vol_mine", kind: "volume", full_name: "users.asha.files" }] },
    },
    [`GET ${WS}/volumes/vol_mine/files`]: {
      json: { files: [file("Late orders.ipynb", "fil_7"), file("old.sql", "fil_8")], folders: [] },
    },
  });
  await statements(page, {});
  await savedQueries(page, {});
  await page.goto("/w/acme/sql");
  await expect(page.getByRole("link", { name: "Late orders" })).toHaveAttribute("href", "/w/acme/notebooks/fil_7");
  await expect(page.getByRole("link", { name: "old.sql" })).toHaveCount(0);
});

test("more files of My files than one page are read when asked", async ({ page }) => {
  const file = (path: string, file_id: string) => ({ path, file_id, size: 10, version: "v", modified_at: NOW });
  await stubApi(page, {
    [`GET ${WS}/lookup?name=me.files&kind=volume`]: {
      json: { items: [{ id: "vol_mine", kind: "volume", full_name: "users.asha.files" }] },
    },
  });
  await page.route(
    (url) => url.pathname === `${WS}/volumes/vol_mine/files`,
    (route) =>
      route.fulfill({
        json: new URL(route.request().url()).searchParams.get("page_token")
          ? { files: [file("Late orders.ipynb", "fil_7")], folders: [] }
          : { files: [file("notes.txt", "fil_8")], folders: [], next_page_token: "p2" },
      }),
  );
  await statements(page, {});
  await savedQueries(page, {});
  await page.goto("/w/acme/sql");
  const list = page.getByRole("region", { name: "Queries and notebooks" });
  const more = list.getByRole("button", { name: "Show more" });
  await more.click();
  await expect(list.getByRole("link", { name: "Late orders" })).toBeVisible();
  await expect(more).toHaveCount(0);
});

test("on a phone the compute can be chosen after a run too", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await stubApi(page);
  await statements(page, {});
  await savedQueries(page, {});
  await page.goto("/w/acme/sql");
  await expect(heading(page)).toHaveText("New query");
  const picker = page.getByRole("button", { name: /Change compute$/ });
  await expect(picker).toBeVisible();
  await typeSql(page, SQL);
  await actions(page).getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByRole("region", { name: "Result rows" })).toBeVisible();
  await expect(picker).toHaveCount(0);
  await page.getByRole("button", { name: "More actions: New query" }).click();
  await page.getByRole("menuitem", { name: "Choose the compute" }).click();
  await expect(picker).toBeInViewport();
  await expect(picker).toBeFocused();
  await expect(page.getByRole("region", { name: "Result rows" })).toBeVisible();
});

test("where the compute is always in sight, the menu does not offer to choose it", async ({ page }) => {
  await stubApi(page);
  await statements(page, {});
  await page.goto("/w/acme/sql");
  await expect(page.getByRole("button", { name: /Change compute$/ })).toBeVisible();
  await page.getByRole("button", { name: "More actions: New query" }).click();
  await expect(page.getByRole("menuitem", { name: "History" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "Choose the compute" })).toHaveCount(0);
});

test("on a phone Save stands beside the name", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await stubApi(page);
  await statements(page, {});
  await savedQueries(page, {});
  await page.goto("/w/acme/sql");
  await expect(heading(page)).toHaveText("New query");
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(page.getByRole("dialog").getByRole("textbox", { name: "Name" })).toBeVisible();
});

test("a saved query is scheduled: the job has its text and the page says when it runs", async ({ page }) => {
  const answers = { ...SCHEDULING };
  const stubs = await stubApi(page, answers);
  await statements(page, {});
  const queries: Record<string, Json> = { [NAME]: saved(NAME, TITLE, SQL) };
  await savedQueries(page, queries);
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await expect(heading(page)).toHaveText(TITLE);
  await actions(page).getByRole("button", { name: "Schedule" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByRole("textbox", { name: "Name" })).toHaveValue(NAME);
  await expect(dialog.getByRole("radio", { name: "Replace a table" })).toBeChecked();
  await expect(dialog.getByText("Later changes to the query do not change the job.")).toBeVisible();

  // The table is needed, whole, and there: nothing is made before.
  const table = dialog.getByRole("combobox", { name: "Table" });
  const go = dialog.getByRole("button", { name: "Schedule" });
  await go.click();
  await expect(table).toHaveAttribute("aria-invalid", "true");
  await table.fill("main.sales.gone");
  await go.click();
  await expect(dialog.getByText(/There is no table/)).toBeVisible();
  const made = () => stubs.sent.filter((s) => s.path === `${WS}/jobs` && s.method === "POST");
  expect(made()).toHaveLength(0);
  await table.fill(TABLE);
  await go.click();
  await expect(dialog).toHaveCount(0);
  const link = state(page).getByRole("link", { name: "Monday to Friday, 06:30" });
  await expect(link).toHaveAttribute("href", "/w/acme/jobs/job_1");
  await expect(actions(page).getByRole("button", { name: "Schedule" })).toHaveCount(0);
  const sent = made()[0]?.request.postDataJSON() as { definition: { tasks: { statements: string[] }[] } };
  expect(sent.definition.tasks[0]?.statements).toEqual([`INSERT OVERWRITE main.sales.daily_volume BY NAME\n${SQL}`]);

  // The browser remembers the job, so a reload does not offer to schedule the query again.
  await page.reload();
  await expect(link).toBeVisible();
  await expect(actions(page).getByRole("button", { name: "Schedule" })).toHaveCount(0);

  // It is this person's: the next one in the same browser is not told of it.
  const schedule = actions(page).getByRole("button", { name: "Schedule" });
  answers["GET /api/v1/me"] = { json: { ...ME, id: "usr_ben" } };
  await page.reload();
  await expect(schedule).toBeVisible();
  await expect(link).toHaveCount(0);
  answers["GET /api/v1/me"] = { json: ME };
  await page.reload();
  await expect(link).toBeVisible();

  // And that query's: another one that got its name later has no job.
  queries[NAME] = { ...saved(NAME, TITLE, "SELECT 2"), id: "sqry_later" };
  await page.reload();
  await expect(schedule).toBeVisible();
  await expect(link).toHaveCount(0);
});

test("a query that got the name of another one does not take the values given to that one", async ({ page }) => {
  await stubApi(page);
  await statements(page, {});
  const queries: Record<string, Json> = { [NAME]: withValues() };
  await savedQueries(page, queries);
  const least = page.getByRole("textbox", { name: "least" });
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await least.fill("5");
  await followLink(page, "/w/acme/alerts");
  await followLink(page, `/w/acme/sql/query:${NAME}`);
  await expect(least).toHaveValue("5");
  await followLink(page, "/w/acme/alerts");
  queries[NAME] = { ...withValues(), id: "sqry_later" };
  await followLink(page, `/w/acme/sql/query:${NAME}`);
  await expect(least).toHaveValue("");
});

const WITH_VALUES = "SELECT * FROM market.trades WHERE region = :region AND quantity > :least";
/** A query with a default for one parameter and none for the other. */
const withValues = (): Json => {
  const q = saved(NAME, TITLE, WITH_VALUES);
  const parameters = [
    { name: "region", type: "string", default: "EU" },
    { name: "least", type: "long" },
  ];
  return { ...q, document: { ...(q.document as Json), parameters } };
};

for (const width of [390, 1440])
  test(`a query with parameters runs and is scheduled with their values, at ${width} px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 844 });
    const stubs = await stubApi(page, { ...SCHEDULING });
    const calls = await statements(page, {});
    await savedQueries(page, { [NAME]: withValues() });
    await page.goto(`/w/acme/sql/query:${NAME}`);
    const values = page.getByRole("group", { name: "Values" });
    const least = values.getByRole("textbox", { name: "least" });
    await expect(values.getByRole("textbox", { name: "region" })).toHaveValue("EU");
    if (width === 390) expect((await least.boundingBox())?.height).toBeGreaterThanOrEqual(44);
    expect(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth)).toBeLessThanOrEqual(0);
    // A name stays beside its field.
    const top = async (l: typeof least) => (await l.boundingBox())!;
    const [name, field] = [await top(values.getByText("least", { exact: true })), await top(least)];
    expect(name.y).toBeGreaterThanOrEqual(field.y);
    expect(name.y + name.height).toBeLessThanOrEqual(field.y + field.height);

    // One has no value: the run waits for it.
    const run = actions(page).getByRole("button", { name: "Run", exact: true });
    await run.click();
    await expect(values.getByText("Give a whole number.")).toBeVisible();
    await expect(least).toBeFocused();
    expect(calls).toEqual([]);
    await least.fill("100");
    await expect(values.getByText("Give a whole number.")).toHaveCount(0);
    await run.click();
    await expect(page.getByRole("region", { name: "Result rows" })).toBeVisible();
    expect(calls[0]?.body?.parameters).toEqual({
      region: { value: "EU", type: "STRING" },
      least: { value: "100", type: "BIGINT" },
    });

    if (width === 390) return;
    await actions(page).getByRole("button", { name: "Schedule" }).click();
    const dialog = page.getByRole("dialog");
    await expect(dialog.getByText("Every run uses these values: region = EU, least = 100")).toBeVisible();
    await dialog.getByRole("combobox", { name: "Table" }).fill(TABLE);
    await dialog.getByRole("button", { name: "Schedule" }).click();
    await expect(dialog).toHaveCount(0);
    const sent = stubs.sent.find((s) => s.path === `${WS}/jobs` && s.method === "POST")?.request.postDataJSON() as {
      definition: { parameters: Json; tasks: { statements: string[] }[] };
    };
    expect(sent.definition.parameters).toEqual({ region: "EU", least: "100" });
    expect(sent.definition.tasks[0]?.statements[0]).toContain("quantity > CAST(:least AS BIGINT)");
  });

for (const width of [390, 1440])
  test(`a query that may only be read is not edited; its copy is, at ${width} px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 844 });
    await stubApi(page);
    const calls = await statements(page, {});
    const writes = await savedQueries(page, { [NAME]: { ...withValues(), privileges: ["READ"] } });
    await page.goto(`/w/acme/sql/query:${NAME}`);
    await expect(state(page)).toContainText("Read only");
    const editor = page.getByRole("textbox", { name: "SQL statement" });
    await expect(editor).toContainText("market.trades");
    await expect(editor).toHaveAttribute("aria-readonly", "true");
    await page.getByRole("textbox", { name: "least" }).fill("5");
    const copy = state(page).getByRole("button", { name: "Copy to edit" });
    if (width === 390) expect((await copy.boundingBox())?.height).toBeGreaterThanOrEqual(44);
    for (const text of [heading(page), copy])
      expect(await text.evaluate((e) => e.scrollWidth - e.clientWidth)).toBeLessThanOrEqual(0);
    expect(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth)).toBeLessThanOrEqual(0);
    await copy.click();

    await expect(heading(page)).toHaveText("New query");
    await expect(editor).toContainText("market.trades");
    await expect(editor).not.toContainText("SELECT 1");
    await expect(page.getByRole("textbox", { name: "least" })).toHaveValue("5");
    await expect(editor).toBeFocused();
    await page.keyboard.insertText(" ");
    await actions(page).getByRole("button", { name: "Run", exact: true }).click();
    await expect.poll(() => calls.length).toBeGreaterThan(0);
    expect(calls[0]?.body?.parameters).toMatchObject({ least: { value: "5", type: "BIGINT" } });
    expect(writes).toEqual([]);

    // Saved under its own name, it declares them too.
    await page.getByRole("button", { name: "Save", exact: true }).first().click();
    const dialog = page.getByRole("dialog");
    await dialog.getByRole("textbox", { name: "Name" }).fill("Mine");
    await dialog.getByRole("button", { name: "Save", exact: true }).click();
    await expect(heading(page)).toHaveText("Mine");
    expect((writes[0]?.body.document as Json).parameters).toEqual((withValues().document as Json).parameters);
  });

test("a copy to edit takes its own defaults, not the values given for the copy before it", async ({ page }) => {
  await stubApi(page);
  const calls = await statements(page, {});
  const other = withValues();
  const document = other.document as Json;
  const [region, least] = document.parameters as Json[];
  await savedQueries(page, {
    [NAME]: { ...withValues(), privileges: ["READ"] },
    other: {
      ...other,
      id: "sqry_other",
      name: "other",
      document: { ...document, title: "Other", parameters: [{ ...region, default: "APAC" }, least] },
      privileges: ["READ"],
    },
  });
  const copy = state(page).getByRole("button", { name: "Copy to edit" });
  const field = (name: string) => page.getByRole("textbox", { name, exact: true });
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await copy.click();
  await expect(heading(page)).toHaveText("New query");
  await field("region").fill("US");
  await field("least").fill("5");
  await followLink(page, "/w/acme/sql/query:other");
  await copy.click();
  await expect(heading(page)).toHaveText("New query");
  await expect(field("region")).toHaveValue("APAC");
  await expect(field("least")).toHaveValue("");
  await field("least").fill("7");
  await actions(page).getByRole("button", { name: "Run", exact: true }).click();
  await expect
    .poll(() => calls[0]?.body?.parameters)
    .toMatchObject({ region: { value: "APAC" }, least: { value: "7" } });
});

test("a copy made after a conflict keeps the values given to it, and the query the ones it had", async ({ page }) => {
  await stubApi(page);
  await statements(page, {});
  await savedQueries(page, { [NAME]: withValues() });
  await page.route(
    (url) => url.pathname.startsWith(`${WS}/saved-queries/`),
    (route) =>
      route.request().method() === "PATCH"
        ? route.fulfill({ status: 412, json: { error: { code: "conflict", message: "changed" } } })
        : route.fallback(),
  );
  await page.goto(`/w/acme/sql/query:${NAME}`);
  const least = page.getByRole("textbox", { name: "least" });
  await least.fill("5");
  await typeSql(page, `${WITH_VALUES} LIMIT 9`);
  await page.getByRole("button", { name: "Save mine as a copy" }).click();
  await expect(heading(page)).toHaveText(`${TITLE} (copy)`);
  await expect(least).toHaveValue("5");
  await least.fill("6");
  const copied = new URL(page.url()).pathname;
  await followLink(page, `/w/acme/sql/query:${NAME}`);
  await expect(heading(page)).toHaveText(TITLE);
  await expect(least).toHaveValue("5");
  await followLink(page, copied);
  await expect(heading(page)).toHaveText(`${TITLE} (copy)`);
  await expect(least).toHaveValue("6");
});

for (const width of [390, 1440])
  test(`a query that may only be read links to its job until that is gone, at ${width} px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 844 });
    const answers = { ...SCHEDULING };
    await stubApi(page, answers);
    await statements(page, {});
    await savedQueries(page, { [NAME]: { ...saved(NAME, TITLE, SQL), privileges: ["READ"] } });
    await page.goto(`/w/acme/sql/query:${NAME}`);
    const open = page.getByRole("button", { name: "Schedule", exact: true });
    await open.click();
    const dialog = page.getByRole("dialog");
    await dialog.getByRole("combobox", { name: "Table" }).fill(TABLE);
    await dialog.getByRole("button", { name: "Schedule" }).click();
    const link = state(page).getByRole("link", { name: "Monday to Friday, 06:30" });
    await expect(link).toHaveAttribute("href", "/w/acme/jobs/job_1");
    await expect(state(page).getByRole("button", { name: "Copy to edit" })).toBeVisible();
    for (const text of [heading(page), link])
      expect(await text.evaluate((e) => e.scrollWidth - e.clientWidth)).toBeLessThanOrEqual(0);
    expect(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth)).toBeLessThanOrEqual(0);

    // Deleted meanwhile: the query can be scheduled again.
    answers[`GET ${WS}/jobs/job_1`] = {
      status: 404,
      json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } },
    };
    await page.reload();
    await expect(heading(page)).toHaveText(TITLE);
    await expect(link).toHaveCount(0);
    await expect(open).toBeVisible();
  });

test("a copy made after a conflict does not take the job of the query along", async ({ page }) => {
  await stubApi(page, { ...SCHEDULING });
  await statements(page, {});
  await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
  await page.route(
    (url) => url.pathname.startsWith(`${WS}/saved-queries/`),
    (route) =>
      route.request().method() === "PATCH"
        ? route.fulfill({ status: 412, json: { error: { code: "conflict", message: "changed" } } })
        : route.fallback(),
  );
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await actions(page).getByRole("button", { name: "Schedule" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("combobox", { name: "Table" }).fill(TABLE);
  await dialog.getByRole("button", { name: "Schedule" }).click();
  const link = state(page).getByRole("link", { name: "Monday to Friday, 06:30" });
  await expect(link).toBeVisible();
  await typeSql(page, "SELECT 'mine'");
  await page.getByRole("button", { name: "Save mine as a copy" }).click();
  await expect(heading(page)).toHaveText(`${TITLE} (copy)`);
  await expect(actions(page).getByRole("button", { name: "Schedule" })).toBeVisible();
  await expect(link).toHaveCount(0);
  await followLink(page, `/w/acme/sql/query:${NAME}`);
  await expect(link).toBeVisible();
});

test("the job is what the window said when Schedule was pressed", async ({ page }) => {
  const { held, open: answer } = gate();
  const stubs = await stubApi(page, { ...SCHEDULING });
  await statements(page, {});
  await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
  let asked = 0;
  await page.route(
    (url) => url.pathname === `${WS}/lookup` && url.searchParams.get("name") === TABLE,
    async (route) => {
      asked++;
      await held;
      return route.fallback();
    },
  );
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await actions(page).getByRole("button", { name: "Schedule" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("combobox", { name: "Table" }).fill(TABLE);
  await dialog.getByRole("button", { name: "Schedule" }).click();
  await expect.poll(() => asked).toBe(1);
  // What changes while the table is looked up is not sent.
  await dialog.getByRole("textbox", { name: "Name" }).evaluate((el: HTMLInputElement) => {
    el.value = "changed";
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await dialog.getByRole("radio", { name: "Add to a table" }).evaluate((el: HTMLInputElement) => el.click());
  answer();
  await expect(dialog).toHaveCount(0);
  const sent = stubs.sent.find((s) => s.path === `${WS}/jobs` && s.method === "POST")?.request.postDataJSON() as Json;
  expect(sent.name).toBe(NAME);
  expect(JSON.stringify(sent)).toContain("INSERT OVERWRITE");
});

test("a schedule goes to the workspace its window was opened in, when the name goes to another one", async ({
  page,
}) => {
  const stubs = await stubApi(page, { ...SCHEDULING });
  await page.clock.setFixedTime(new Date(NOW));
  await statements(page, {});
  await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await actions(page).getByRole("button", { name: "Schedule" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("combobox", { name: "Table" }).fill("main.sales.gone");
  // Acme is the other one now. The first try's 404 makes the page look the names up anew.
  let named = 0;
  const [acme, beta] = WORKSPACES.items;
  const items = [
    { ...acme, name: "acme-old" },
    { ...beta, name: "acme" },
  ];
  await page.route(
    (url) => url.pathname === "/api/v1/org/workspaces",
    (route) => {
      named++;
      return route.fulfill({ json: { items } });
    },
  );
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
  const go = dialog.locator("footer .k-btn--primary");
  await go.click();
  await expect(dialog.getByRole("combobox", { name: "Table" })).toHaveAttribute("aria-invalid", "true");
  await dialog.getByRole("combobox", { name: "Table" }).fill(TABLE);
  // The names offered are those of the workspace the job goes to.
  const offers = () => stubs.sent.filter((s) => s.path.endsWith("/search") && s.request.url().includes("daily_volume"));
  await expect.poll(() => offers().length).toBeGreaterThan(0);
  await go.click();
  await expect(dialog).toHaveCount(0);
  // The page knows the other one now: the job is still read, and opened, where it was made.
  await expect.poll(() => named).toBeGreaterThan(0);
  const link = page.getByRole("link", { name: "Monday to Friday, 06:30" });
  await expect(link).toHaveAttribute("href", `/w/${acme?.id ?? ""}/jobs/job_1`);
  await expect(actions(page).getByRole("button", { name: "Schedule" })).toHaveCount(0);
  const read = stubs.sent.filter((s) => s.path.endsWith("/jobs/job_1"));
  expect(new Set(read.map((s) => s.path))).toEqual(new Set([`${WS}/jobs/job_1`]));
  const searched = stubs.sent.filter((s) => s.path.endsWith("/search"));
  expect(new Set(searched.map((s) => s.path))).toEqual(new Set([`${WS}/search`]));
  const posts = stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith("/jobs"));
  expect(posts.map((s) => s.path)).toEqual([`${WS}/jobs`]);
  const looked = stubs.sent.filter((s) => s.path.endsWith("/lookup"));
  expect(new Set(looked.map((s) => s.path))).toEqual(new Set([`${WS}/lookup`]));
});

for (const then of ["goes to another one", "can no longer be looked up"]) {
  test(`a query is saved in the workspace its window was opened in, when the name ${then}`, async ({ page }) => {
    const stubs = await stubApi(page);
    await page.clock.setFixedTime(new Date(NOW));
    await statements(page, {});
    const writes = await savedQueries(page, {});
    await page.goto("/w/acme/sql");
    await typeSql(page, SQL);
    await actions(page).getByRole("button", { name: "Save", exact: true }).click();
    const dialog = page.getByRole("dialog");
    await dialog.getByRole("textbox", { name: "Name" }).fill(TITLE);
    // Acme is the other one now. The first try's 404 makes the page look the names up anew.
    const [acme, beta] = WORKSPACES.items;
    const items = [
      { ...acme, name: "acme-old" },
      { ...beta, name: "acme" },
    ];
    await page.route(
      (url) => url.pathname === "/api/v1/org/workspaces",
      (route) =>
        route.fulfill(
          then === "goes to another one"
            ? { json: { items } }
            : { status: 400, json: { error: { code: "internal", message: "no" } } },
        ),
    );
    const posts: string[] = [];
    await page.route(
      (url) => url.pathname.endsWith("/saved-queries"),
      (route) => {
        if (route.request().method() !== "POST") return route.fallback();
        posts.push(new URL(route.request().url()).pathname);
        if (posts.length > 1) return route.fallback();
        return route.fulfill({ status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } } });
      },
    );
    await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
    const go = dialog.locator("footer .k-btn--primary");
    await go.click();
    await expect(dialog.getByRole("alert")).toBeVisible();
    await go.click();
    await expect(dialog).toHaveCount(0);
    // It opens where it was saved, and its edits go there too.
    await expect(page).toHaveURL(new RegExp(`/w/${acme?.id ?? ""}/sql/query(:|%3A)${NAME}$`));
    await expect(heading(page)).toHaveText(TITLE);
    await typeSql(page, "SELECT 2");
    await expect.poll(() => writes.length).toBe(2);
    const list = `${WS}/saved-queries`;
    expect(posts).toEqual([list, list]);
    const all = stubs.sent.filter((s) => s.path.includes("/saved-queries"));
    expect(all.filter((s) => s.method !== "GET" && !s.path.startsWith(list))).toEqual([]);
  });
}

for (const when of ["made before", "answered after"]) {
  test(`a new query saved after its workspace's name went to another one keeps its job, ${when} the save`, async ({
    page,
  }) => {
    await stubApi(page, { ...SCHEDULING });
    await page.clock.setFixedTime(new Date(NOW));
    await statements(page, {});
    const writes = await savedQueries(page, {});
    const jobs = await hold(page, "POST", `${WS}/jobs`);
    if (when === "made before") jobs.answer();
    await page.goto("/w/acme/sql");
    await typeSql(page, SQL);
    const schedule = actions(page).getByRole("button", { name: "Schedule" });
    await schedule.click();
    const dialog = page.getByRole("dialog");
    await dialog.getByRole("textbox", { name: "Name" }).fill(NAME);
    await dialog.getByRole("radio", { name: "Only check" }).check();
    await dialog.getByRole("button", { name: "Schedule" }).click();
    await expect.poll(() => jobs.count.asked).toBe(1);
    const link = page.getByRole("link", { name: "Monday to Friday, 06:30" });
    if (when === "made before") await expect(link).toBeVisible();
    else await page.keyboard.press("Escape");
    await expect(dialog).toHaveCount(0);

    await actions(page).getByRole("button", { name: "Save", exact: true }).click();
    await dialog.getByRole("textbox", { name: "Name" }).fill(TITLE);
    const [acme, beta] = WORKSPACES.items;
    const items = [
      { ...acme, name: "acme-old" },
      { ...beta, name: "acme" },
    ];
    await page.route(
      (url) => url.pathname === "/api/v1/org/workspaces",
      (route) => route.fulfill({ json: { items } }),
    );
    // A 404 makes the page look the names up anew.
    let refused = false;
    await page.route(
      (url) => url.pathname.endsWith("/saved-queries"),
      (route) => {
        if (route.request().method() !== "POST" || refused) return route.fallback();
        refused = true;
        return route.fulfill({ status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } } });
      },
    );
    await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
    const go = dialog.locator("footer .k-btn--primary");
    await go.click();
    await expect(dialog.getByRole("alert")).toBeVisible();
    await go.click();
    await expect(page).toHaveURL(new RegExp(`/w/${acme?.id ?? ""}/sql/query(:|%3A)${NAME}$`));
    await expect(heading(page)).toHaveText(TITLE);
    jobs.answer();
    await expect(link).toBeVisible();
    await expect(schedule).toHaveCount(0);
    expect(writes).toHaveLength(1);
  });
}

for (const moved of [false, true]) {
  test(`no job read before stays listed once the query's own job is gone${moved ? ", also once the workspace is not found by its name" : ""}`, async ({
    page,
  }) => {
    const JOBS = `GET ${WS}/jobs`;
    const one = (SCHEDULING[`GET ${WS}/jobs/job_1`] as { json: { definition: object } }).json;
    // The list shows more of a job than the query's page does.
    const who = { id: "usr_1", kind: "user", name: "Priya Shah" };
    const job = {
      ...one,
      definition: { ...one.definition, tasks: [{ key: "query", kind: "sql", sql: SQL }] },
      owner: who,
      run_as: who,
      managed_by: "ui",
      created_at: NOW,
      updated_at: NOW,
      current_version: 1,
      version: 1,
    };
    const other = { ...job, id: "job_2", name: "another-job" };
    const answers: Overrides = { ...SCHEDULING, [JOBS]: { json: { items: [job, other] } } };
    await stubApi(page, answers);
    await page.clock.setFixedTime(new Date(NOW));
    await statements(page, {});
    await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
    await page.goto(`/w/acme/sql/query:${NAME}`);
    await actions(page).getByRole("button", { name: "Schedule" }).click();
    const dialog = page.getByRole("dialog");
    await dialog.getByRole("combobox", { name: "Table" }).fill(TABLE);
    await dialog.getByRole("button", { name: "Schedule" }).click();
    await expect(page.getByRole("link", { name: "Monday to Friday, 06:30" })).toBeVisible();
    await followLink(page, "/w/acme/jobs");
    const listed = page.locator("main").getByText(NAME).first();
    const beside = page.locator("main").getByText("another-job").first();
    await expect(listed).toBeVisible();
    await expect(beside).toBeVisible();
    answers[JOBS] = { json: { items: [other] } };
    answers[`GET ${WS}/jobs/job_1`] = {
      status: 404,
      json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } },
    };
    if (moved) {
      // The job's 404 has the name looked up anew, and the person is no longer in the workspace.
      await page.route(
        (url) => url.pathname === "/api/v1/org/workspaces",
        (route) => route.fulfill({ json: { items: [] } }),
      );
      await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
    }
    await followLink(page, `/w/acme/sql/query:${NAME}`);
    await expect(actions(page).getByRole("button", { name: "Schedule" })).toBeVisible();
    // The list cannot be read again: what was read before is all there is.
    const list = await hold(page, "GET", `${moved ? "/api/v1/w/acme" : WS}/jobs`);
    await followLink(page, "/w/acme/jobs");
    await settle(page);
    await expect(listed).toHaveCount(0);
    await expect(beside).toHaveCount(0);
    list.answer();
    // What the person may still read is back with the next answer.
    if (!moved) await expect(beside).toBeVisible();
    await expect(listed).toHaveCount(0);
  });
}

test("a saved query keeps its job after its workspace was renamed, by the new name and by the id", async ({ page }) => {
  await stubApi(page, { ...SCHEDULING });
  await page.clock.setFixedTime(new Date(NOW));
  await statements(page, {});
  await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await expect(heading(page)).toHaveText(TITLE);
  const schedule = actions(page).getByRole("button", { name: "Schedule" });
  await schedule.click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("textbox", { name: "Name" }).fill(NAME);
  await dialog.getByRole("radio", { name: "Only check" }).check();
  await dialog.getByRole("button", { name: "Schedule" }).click();
  const link = page.getByRole("link", { name: "Monday to Friday, 06:30" });
  await expect(link).toBeVisible();

  const [acme, beta] = WORKSPACES.items;
  await page.route(
    (url) => url.pathname === "/api/v1/org/workspaces",
    (route) => route.fulfill({ json: { items: [{ ...acme, name: "acme-new" }, beta] } }),
  );
  for (const at of ["acme-new", acme?.id ?? ""]) {
    await page.goto(`/w/${at}/sql/query:${NAME}`);
    await expect(heading(page)).toHaveText(TITLE);
    await expect(link).toBeVisible();
    await expect(schedule).toHaveCount(0);
  }
  // Once the job is gone the query can be scheduled again, and it stays forgotten.
  await page.route(
    (url) => url.pathname.endsWith("/jobs/job_1"),
    (route) => route.fulfill({ status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } } }),
  );
  await page.goto(`/w/acme-new/sql/query:${NAME}`);
  await expect(schedule).toBeVisible();
  // It is kept by the query's id under no workspace's name.
  const kept = () =>
    page.evaluate(() => Object.entries(localStorage).filter(([key]) => /^krishiv\.sqlJobs\..*\.$/.test(key)));
  await expect.poll(async () => (await kept()).map(([, jobs]) => jobs)).toEqual(["{}"]);
});

test("a job made again by the workspace's id stays when the one made by its name is found gone", async ({ page }) => {
  const answers: Overrides = { ...SCHEDULING };
  await stubApi(page, answers);
  await page.clock.setFixedTime(new Date(NOW));
  await statements(page, {});
  await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
  const schedule = actions(page).getByRole("button", { name: "Schedule" });
  const link = page.getByRole("link", { name: "Monday to Friday, 06:30" });
  const make = async (at: string) => {
    await page.goto(`/w/${at}/sql/query:${NAME}`);
    await expect(heading(page)).toHaveText(TITLE);
    await schedule.click();
    const dialog = page.getByRole("dialog");
    await dialog.getByRole("textbox", { name: "Name" }).fill(NAME);
    await dialog.getByRole("radio", { name: "Only check" }).check();
    await dialog.getByRole("button", { name: "Schedule" }).click();
    await expect(link).toBeVisible();
  };
  await make("acme");
  answers[`POST ${WS}/jobs`] = { status: 201, json: { id: "job_2", name: NAME } };
  answers[`GET ${WS}/jobs/job_2`] = SCHEDULING[`GET ${WS}/jobs/job_1`];
  answers[`GET ${WS}/jobs/job_1`] = { status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } } };
  await make(WORKSPACES.items[0]?.id ?? "");

  // By the name the old job is still known first. Its end is not the new one's.
  const old = page.waitForResponse((r) => r.url().endsWith("/jobs/job_1") && r.status() === 404);
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await old;
  await expect(link).toHaveAttribute("href", /\/jobs\/job_2$/);
  await expect(schedule).toHaveCount(0);
  await page.reload();
  await expect(link).toHaveAttribute("href", /\/jobs\/job_2$/);
  await expect(schedule).toHaveCount(0);
});

for (const what of ["Save", "Schedule"] as const) {
  test(`${what} sends nothing when it could not be learnt whose the workspace's name is`, async ({ page }) => {
    const stubs = await stubApi(page, { ...SCHEDULING });
    await page.clock.setFixedTime(new Date(NOW));
    await statements(page, {});
    const writes = await savedQueries(page, {});
    await page.goto("/w/acme/sql");
    await typeSql(page, SQL);
    // A read of the page still on its way would be the one that asks, and Run would then send nothing.
    await stubs.idle();
    // A name is looked up anew after a 404, and that look-up fails.
    const gone = (url: URL) => url.pathname === `${WS}/statements`;
    await page.route(gone, (route) =>
      route.fulfill({ status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } } }),
    );
    let fails = true;
    let asked = 0;
    await page.route(
      (url) => url.pathname === "/api/v1/org/workspaces",
      (route) => {
        asked++;
        return fails
          ? route.fulfill({ status: 400, json: { error: { code: "internal", message: "no" } } })
          : route.fallback();
      },
    );
    await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
    const refused = page.waitForResponse((r) => gone(new URL(r.url())) && r.status() === 404);
    await actions(page).getByRole("button", { name: "Run", exact: true }).click();
    await refused;
    const open = actions(page).getByRole("button", { name: what, exact: true });
    await open.click();
    const dialog = page.getByRole("dialog");
    await expect.poll(() => asked).toBeGreaterThan(0);
    await dialog.getByRole("textbox", { name: "Name" }).fill(NAME);
    if (what === "Schedule") await dialog.getByRole("radio", { name: "Only check" }).check();
    const go = dialog.locator("footer .k-btn--primary");
    await go.click();
    await expect(dialog.getByRole("alert")).toContainText("the console could not check where");
    // By now the name can be another workspace's: this window does not ask again.
    fails = false;
    await go.click();
    await expect(dialog.getByRole("alert")).toContainText("the console could not check where");
    await settle(page);
    expect(writes).toHaveLength(0);
    expect(stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith("/jobs"))).toHaveLength(0);
    await page.keyboard.press("Escape");
    await expect(dialog).toHaveCount(0);
    await open.click();
    await expect(dialog.getByRole("alert")).toHaveCount(0);
  });
}

const ID = WS.slice("/api/v1/w/".length);
// `jobs`: the address the jobs' pages were read under, the workspace's name or its id.
for (const [at, jobs, moved, how] of [
  ["acme", "acme", false, ""],
  ["acme", "acme", true, ", also once the workspace is not found by its name"],
  [ID, ID, false, ", also by its id"],
  [ID, "acme", false, ", also where the jobs were read by the workspace's name"],
  ["acme", ID, false, ", also where the jobs were read by the workspace's id"],
] as const) {
  test(`no job read before stays listed once the query's own job is gone${how}`, async ({ page }) => {
    const JOBS = `GET ${WS}/jobs`;
    const one = (SCHEDULING[`GET ${WS}/jobs/job_1`] as { json: { definition: object } }).json;
    // The list shows more of a job than the query's page does.
    const who = { id: "usr_1", kind: "user", name: "Priya Shah" };
    const job = {
      ...one,
      definition: { ...one.definition, tasks: [{ key: "query", kind: "sql", statements: [SQL] }] },
      owner: who,
      run_as: who,
      managed_by: "ui",
      created_at: NOW,
      updated_at: NOW,
      current_version: 1,
      version: 1,
    };
    const other = { ...job, id: "job_2", name: "another-job" };
    const answers: Overrides = { ...SCHEDULING, [JOBS]: { json: { items: [job, other] } } };
    await stubApi(page, answers);
    await page.clock.setFixedTime(new Date(NOW));
    await statements(page, {});
    await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
    await page.goto(`/w/${at}/sql/query:${NAME}`);
    await actions(page).getByRole("button", { name: "Schedule" }).click();
    const dialog = page.getByRole("dialog");
    await dialog.getByRole("combobox", { name: "Table" }).fill(TABLE);
    await dialog.getByRole("button", { name: "Schedule" }).click();
    await expect(page.getByRole("link", { name: "Monday to Friday, 06:30" })).toBeVisible();
    await followLink(page, `/w/${jobs}/jobs`);
    const listed = page.locator("main").getByText(NAME).first();
    const beside = page.locator("main").getByText("another-job").first();
    await expect(listed).toBeVisible();
    await expect(beside).toBeVisible();
    answers[JOBS] = { json: { items: [other] } };
    answers[`GET ${WS}/jobs/job_1`] = {
      status: 404,
      json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } },
    };
    if (moved) {
      // The job's 404 has the name looked up anew, and the person is no longer in the workspace.
      await page.route(
        (url) => url.pathname === "/api/v1/org/workspaces",
        (route) => route.fulfill({ json: { items: [] } }),
      );
      await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
    }
    await followLink(page, `/w/${at}/sql/query:${NAME}`);
    await expect(actions(page).getByRole("button", { name: "Schedule" })).toBeVisible();
    // The list cannot be read again: what was read before is all there is.
    const list = await hold(page, "GET", `${moved ? "/api/v1/w/acme" : WS}/jobs`);
    await followLink(page, `/w/${jobs}/jobs`);
    await settle(page);
    await expect(listed).toHaveCount(0);
    await expect(beside).toHaveCount(0);
    list.answer();
    // What the person may still read is back with the next answer.
    if (!moved) await expect(beside).toBeVisible();
    await expect(listed).toHaveCount(0);
  });
}

/** A job as its own page reads it. */
const fullJob = (id: string, name: string) => {
  const one = (SCHEDULING[`GET ${WS}/jobs/job_1`] as { json: { definition: object } }).json;
  const who = { id: "usr_1", kind: "user", name: "Priya Shah" };
  return {
    ...one,
    id,
    name,
    definition: {
      ...one.definition,
      parameters: { day: "today" },
      tasks: [{ key: "query", kind: "sql", statements: [SQL] }],
    },
    owner: who,
    run_as: who,
    managed_by: "ui",
    created_at: NOW,
    updated_at: NOW,
    current_version: 1,
    version: 1,
  };
};
const GONE = { status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } } };

/** The query's job is asked for when the query is opened at `at` again, and its 404 comes only with `answer`. */
async function lateGone(page: Page, answers: Overrides, at: string, jobs = at) {
  const stubs = await stubApi(page, answers);
  await page.clock.setFixedTime(new Date(NOW));
  await statements(page, {});
  await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
  await page.goto(`/w/${at}/sql/query:${NAME}`);
  await actions(page).getByRole("button", { name: "Schedule" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("combobox", { name: "Table" }).fill(TABLE);
  await dialog.getByRole("button", { name: "Schedule" }).click();
  await expect(page.getByRole("link", { name: "Monday to Friday, 06:30" })).toBeVisible();
  await followLink(page, `/w/${jobs}/jobs`);
  answers[`GET ${WS}/jobs/job_1`] = GONE;
  const late = await hold(page, "GET", `${WS}/jobs/job_1`);
  await followLink(page, `/w/${at}/sql/query:${NAME}`);
  await expect.poll(() => late.count.asked).toBeGreaterThan(0);
  const answer = async () => {
    const gone = page.waitForResponse((r) => new URL(r.url()).pathname === `${WS}/jobs/job_1`);
    late.answer();
    await gone;
  };
  return { stubs, answer, asked: () => late.count.asked };
}

test("a query whose job is gone can be scheduled again while the names of the workspaces cannot be read", async ({
  page,
}) => {
  const { stubs, answer, asked } = await lateGone(page, { ...SCHEDULING }, ID, "acme");
  await stubs.idle();
  const before = asked();
  // The 404 has the names looked up anew, and that answer does not come.
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
  await hold(page, "GET", "/api/v1/org/workspaces");
  await answer();
  await expect(actions(page).getByRole("button", { name: "Schedule" })).toBeVisible();
  expect(asked()).toBe(before);
});

const BETA_JOB = {
  [`GET /api/v1/w/${WORKSPACES.items[1]?.id ?? ""}/jobs/job_9`]: { json: fullJob("job_9", "beta-job") },
};

test("a late answer that the query's job is gone keeps what is typed on another workspace's job", async ({ page }) => {
  const { stubs, answer } = await lateGone(page, { ...SCHEDULING, ...BETA_JOB }, "acme");
  await followLink(page, "/w/beta/jobs/job_9");
  await page.getByRole("button", { name: "Run now" }).click();
  const day = page.getByRole("form", { name: "Parameters of this run" }).getByLabel("day");
  await day.fill("2026-11-27");
  await stubs.idle();
  const asked = stubs.sent.length;
  await answer();
  await stubs.idle();
  await expect(day).toHaveValue("2026-11-27");
  // Nothing of it is read again: each read of a run's output is in the audit log.
  expect(stubs.sent.slice(asked).filter((s) => s.path.includes(`/w/${WORKSPACES.items[1]?.id ?? ""}/`))).toEqual([]);
});

test("a late answer that the query's job is gone hides the job in the editor when another workspace has the name by now, and keeps what is typed", async ({
  page,
}) => {
  const [acme, beta] = WORKSPACES.items;
  const { stubs, answer } = await lateGone(page, { ...SCHEDULING, ...BETA_JOB }, "acme");
  const items = [
    { ...acme, name: "acme-old" },
    { ...beta, name: "acme" },
  ];
  await page.route(
    (url) => url.pathname === "/api/v1/org/workspaces",
    (route) => route.fulfill({ json: { items } }),
  );
  // A 404 has the names looked up anew.
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
  const missed = page.waitForResponse((r) => new URL(r.url()).pathname === `${WS}/jobs/job_8`);
  await followLink(page, "/w/acme/jobs/job_8");
  await missed;
  await followLink(page, "/w/acme/jobs/job_9/edit?step=query");
  const sql = page.getByLabel("Statement 1");
  await sql.fill("SELECT 7");
  await stubs.idle();
  // What shows can have been asked of the workspace that had the name before. It cannot be read again yet.
  const again = await hold(page, "GET", `/api/v1/w/${beta?.id ?? ""}/jobs/job_9`);
  await answer();
  await expect.poll(() => again.count.asked).toBeGreaterThan(0);
  await expect(sql).toHaveCount(0);
  again.answer();
  await expect(sql).toHaveValue("SELECT 7");
});

for (const [at, shown] of [
  [ID, "acme"],
  ["acme", ID],
] as const) {
  test(`a late answer that the query's job is gone hides a job that is open at ${shown}`, async ({ page }) => {
    const { stubs, answer } = await lateGone(
      page,
      { ...SCHEDULING, [`GET ${WS}/jobs/job_2`]: { json: fullJob("job_2", "another-job") } },
      at,
    );
    await followLink(page, `/w/${shown}/jobs/job_2`);
    const job = page.getByRole("button", { name: "More actions: another-job" });
    await expect(job).toBeVisible();
    await stubs.idle();
    // It cannot be read again: what was read before is all there is.
    const again = await hold(page, "GET", `${WS}/jobs/job_2`);
    await answer();
    await expect.poll(() => again.count.asked).toBeGreaterThan(0);
    await expect(job).toHaveCount(0);
    again.answer();
    // The person may still read it.
    await expect(job).toBeVisible();
  });
}

test("a schedule is not made when no workspace has the name of the page", async ({ page }) => {
  const stubs = await stubApi(page, { ...SCHEDULING });
  await page.clock.setFixedTime(new Date(NOW));
  await statements(page, {});
  await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
  await page.goto(`/w/acme/sql/query:${NAME}`);
  const open = actions(page).getByRole("button", { name: "Schedule" });
  await expect(open).toBeVisible();
  await page.route(
    (url) => url.pathname === "/api/v1/org/workspaces",
    (route) => route.fulfill({ json: { items: [] } }),
  );
  // A name is looked up anew after a 404.
  const gone = (url: URL) => url.pathname === `${WS}/statements`;
  await page.route(gone, (route) =>
    route.fulfill({ status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } } }),
  );
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
  const refused = page.waitForResponse((r) => gone(new URL(r.url())) && r.status() === 404);
  await actions(page).getByRole("button", { name: "Run", exact: true }).click();
  await refused;
  await open.click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("radio", { name: "Only check" }).check();
  await dialog.locator("footer .k-btn--primary").click();
  await expect(dialog.getByText("Nothing was saved. The address of this page no longer works")).toBeVisible();
  expect(stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith("/jobs"))).toEqual([]);
});

test("the table changed while the job is being made does not let Schedule make a second one", async ({ page }) => {
  const { held, open: answer } = gate();
  const stubs = await stubApi(page, { ...SCHEDULING });
  await statements(page, {});
  await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
  let made = 0;
  await page.route(
    (url) => url.pathname === `${WS}/jobs`,
    async (route) => {
      if (route.request().method() !== "POST") return route.fallback();
      made++;
      await held;
      return route.fallback();
    },
  );
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await actions(page).getByRole("button", { name: "Schedule" }).click();
  const dialog = page.getByRole("dialog");
  const go = dialog.locator("footer .k-btn--primary");
  await dialog.getByRole("combobox", { name: "Table" }).fill(TABLE);
  await go.click();
  await expect.poll(() => made).toBe(1);
  await expect(go).toBeDisabled();
  await dialog.getByRole("combobox", { name: "Table" }).evaluate((el: HTMLInputElement) => {
    el.value = "main.sales.other";
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await expect(go).toBeDisabled();
  answer();
  await expect(dialog).toHaveCount(0);
  expect(stubs.sent.filter((s) => s.path === `${WS}/jobs` && s.method === "POST")).toHaveLength(1);
});

test("a job name that is taken is said at the name", async ({ page }) => {
  await stubApi(page, {
    ...SCHEDULING,
    [`POST ${WS}/jobs`]: {
      status: 409,
      json: { error: { code: "conflict", class: "KRISHIV_JOB_NAME_TAKEN", message: "taken" } },
    },
  });
  await statements(page, {});
  await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await actions(page).getByRole("button", { name: "Schedule" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("radio", { name: "Only check" }).check();
  await dialog.getByRole("button", { name: "Schedule" }).click();
  await expect(dialog.getByText("A job with this name exists already. Choose another name.")).toBeVisible();
  await expect(dialog.getByRole("textbox", { name: "Name" })).toHaveAttribute("aria-invalid", "true");
});

test("a query that must return no rows is scheduled without a table", async ({ page }) => {
  const stubs = await stubApi(page, { ...SCHEDULING });
  await statements(page, {});
  await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await actions(page).getByRole("button", { name: "Schedule" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("radio", { name: "Only check" }).check();
  await expect(dialog.getByRole("combobox", { name: "Table" })).toHaveCount(0);
  await dialog.getByRole("button", { name: "Schedule" }).click();
  await expect(dialog).toHaveCount(0);
  const sent = stubs.sent.find((s) => s.path === `${WS}/jobs` && s.method === "POST");
  expect(sent?.request.postData()).toContain("raise_error");
});

test("a query whose job was deleted can be scheduled again", async ({ page }) => {
  await stubApi(page, {
    ...SCHEDULING,
    [`GET ${WS}/jobs/job_1`]: { status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } } },
  });
  await statements(page, {});
  await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
  await page.goto(`/w/acme/sql/query:${NAME}`);
  const open = actions(page).getByRole("button", { name: "Schedule" });
  await open.click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("radio", { name: "Only check" }).check();
  await dialog.getByRole("button", { name: "Schedule" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(open).toBeVisible();
  await expect(state(page).getByRole("link")).toHaveCount(0);
});

test("a query whose job was deleted a moment after it was read can be scheduled again when it is opened", async ({
  page,
}) => {
  const answers: Overrides = { ...SCHEDULING };
  await stubApi(page, answers);
  await statements(page, {});
  await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
  await page.goto(`/w/acme/sql/query:${NAME}`);
  const open = actions(page).getByRole("button", { name: "Schedule" });
  await open.click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("radio", { name: "Only check" }).check();
  // The link's words are known before the job is read: the read itself is what a later visit could go by.
  const read = page.waitForResponse((r) => r.request().method() === "GET" && r.url().endsWith(`${WS}/jobs/job_1`));
  await dialog.getByRole("button", { name: "Schedule" }).click();
  await (await read).finished();
  const link = state(page).getByRole("link", { name: "Monday to Friday, 06:30" });
  await expect(link).toBeVisible();
  await followLink(page, "/w/acme/computes");
  answers[`GET ${WS}/jobs/job_1`] = { status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } } };
  await followLink(page, `/w/acme/sql/query:${NAME}`);
  await expect(open).toBeVisible();
  await expect(link).toHaveCount(0);
});

test("a new query that is not saved is scheduled: the page says when it runs", async ({ page }) => {
  await stubApi(page, { ...SCHEDULING });
  await statements(page, {});
  await page.goto("/w/acme/sql");
  await expect(heading(page)).toHaveText("New query");
  await expect(state(page)).toHaveText("Not saved");
  await actions(page).getByRole("button", { name: "Schedule" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("textbox", { name: "Name" }).fill(NAME);
  await dialog.getByRole("radio", { name: "Only check" }).check();
  await dialog.getByRole("button", { name: "Schedule" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(heading(page)).toHaveText("New query");
  const link = state(page).getByRole("link", { name: "Monday to Friday, 06:30" });
  await expect(link).toBeVisible();
  // It is still scheduled after a look at another page.
  await followLink(page, "/w/acme/alerts");
  await followLink(page, "/w/acme/sql");
  await expect(heading(page)).toHaveText("New query");
  await expect(link).toBeVisible();
});

test("a schedule answered after its new query was saved under a name belongs to that query", async ({ page }) => {
  await stubApi(page, { ...SCHEDULING });
  await statements(page, {});
  await savedQueries(page, {});
  const { held, open: answer } = gate();
  let asked = 0;
  await page.route(
    (url) => url.pathname === `${WS}/jobs`,
    async (route) => {
      if (route.request().method() !== "POST") return route.fallback();
      asked++;
      await held;
      return route.fallback();
    },
  );
  await page.goto("/w/acme/sql");
  await expect(heading(page)).toHaveText("New query");
  await typeSql(page, SQL);
  await actions(page).getByRole("button", { name: "Schedule" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("textbox", { name: "Name" }).fill(NAME);
  await dialog.getByRole("radio", { name: "Only check" }).check();
  await dialog.getByRole("button", { name: "Schedule" }).click();
  await expect.poll(() => asked).toBe(1);
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(dialog).toHaveCount(0);
  await actions(page).getByRole("button", { name: "Save", exact: true }).click();
  await dialog.getByRole("textbox", { name: "Name" }).fill(TITLE);
  await dialog.getByRole("button", { name: "Save", exact: true }).click();
  await expect(heading(page)).toHaveText(TITLE);
  const link = state(page).getByRole("link", { name: "Monday to Friday, 06:30" });
  await expect(link).toHaveCount(0);
  answer();
  await expect(link).toBeVisible();
  // The next new query has no job.
  await followLink(page, "/w/acme/sql");
  await expect(heading(page)).toHaveText("New query");
  await expect(state(page)).toHaveText("Not saved");
  await expect(link).toHaveCount(0);
});

for (const [who, json] of [
  [
    "a server that does not have Jobs open",
    { ...CAPABILITIES_CREATE_JOB, pages: CAPABILITIES.pages.filter((p) => p !== "jobs") },
  ],
  ["a person who may see jobs and not create one", { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, job: [] } }],
] as const)
  test(`${who}: no Schedule, on a wide screen or a phone`, async ({ page }) => {
    await stubApi(page, { [`GET ${WS}/me/capabilities`]: { json } });
    await statements(page, {});
    const answered = page.waitForResponse((r) => r.url().endsWith("/me/capabilities"));
    await page.goto("/w/acme/sql");
    await answered;
    for (const size of [
      { width: 1440, height: 900 },
      { width: 390, height: 844 },
    ]) {
      await page.setViewportSize(size);
      await expect(actions(page).getByRole("button", { name: "Run", exact: true })).toBeVisible();
      await expect(page.getByRole("button", { name: "Save", exact: true })).toBeVisible();
      await expect(page.getByRole("button", { name: "Schedule" })).toHaveCount(0);
    }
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
      test("the schedule window fits and asks what happens with the rows", async ({ page }, info) => {
        await stubApi(page, { ...SCHEDULING });
        await statements(page, {});
        await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
        await page.goto(`/w/acme/sql/query:${NAME}`);
        await actions(page).getByRole("button", { name: "Schedule" }).click();
        const dialog = page.getByRole("dialog");
        await dialog.getByRole("combobox", { name: "Table" }).fill(TABLE);
        await expect(dialog.getByText(/30 Nov|Nov 30/)).toBeVisible();
        expect(await dialog.evaluate((d) => d.scrollWidth - d.clientWidth)).toBeLessThanOrEqual(0);
        for (const label of await dialog.locator(".sch-rows label").all())
          expect((await label.boundingBox())?.height).toBeGreaterThanOrEqual(44);
        // The buttons stay in sight; what does not fit scrolls above them.
        await expect(dialog.getByRole("button", { name: "Schedule" })).toBeInViewport({ ratio: 1 });
        await page.screenshot({ path: info.outputPath(`schedule-${width}-${colorScheme}.png`) });

        // Then the page says when it runs, beside the whole name.
        await dialog.getByRole("button", { name: "Schedule" }).click();
        await expect(dialog).toHaveCount(0);
        const link = state(page).getByRole("link", { name: "Monday to Friday, 06:30" });
        await expect(link).toBeInViewport({ ratio: 1 });
        for (const text of [heading(page), link])
          expect(await text.evaluate((e) => e.scrollWidth - e.clientWidth)).toBeLessThanOrEqual(0);
        if (width === 390) expect((await link.boundingBox())?.height).toBeGreaterThanOrEqual(44);
        expect(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth)).toBeLessThanOrEqual(0);
        await page.screenshot({ path: info.outputPath(`scheduled-${width}-${colorScheme}.png`) });
      });
    });
  }
}

test("a division by zero in a query that may only be read offers the line, not a change", async ({ page }) => {
  await stubApi(page);
  await statements(page, {
    state: () =>
      statement("failed", {
        error: {
          code: "KRISHIV_STATEMENT_FAILED",
          class: "DIVIDE_BY_ZERO",
          sqlstate: "22012",
          message: "Division by zero.",
          position: { start: 17, stop: 27 },
        },
      }),
  });
  const text = "SELECT id,\n  sum(price / qty) AS paid\nFROM trades";
  await savedQueries(page, { [NAME]: { ...saved(NAME, TITLE, text), privileges: ["READ"] } });
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await expect(state(page)).toContainText("Read only");
  await actions(page).getByRole("button", { name: "Run", exact: true }).click();
  const alert = page.getByRole("alert");
  await expect(alert.getByRole("heading")).toHaveText("Division by zero");
  await expect(alert.getByRole("button")).toHaveText(["Go to line 2"]);
});

test("a second copy to edit does not take the schedule of the first", async ({ page }) => {
  await stubApi(page, { ...SCHEDULING });
  await statements(page, {});
  await savedQueries(page, {
    [NAME]: { ...saved(NAME, TITLE, SQL), privileges: ["READ"] },
    other: { ...saved("other", "Other", "SELECT 2"), privileges: ["READ"] },
  });
  const copy = state(page).getByRole("button", { name: "Copy to edit" });
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await copy.click();
  await expect(heading(page)).toHaveText("New query");
  const schedule = actions(page).getByRole("button", { name: "Schedule" });
  await schedule.click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("textbox", { name: "Name" }).fill(NAME);
  await dialog.getByRole("combobox", { name: "Table" }).fill(TABLE);
  await dialog.getByRole("button", { name: "Schedule" }).click();
  const link = page.getByRole("link", { name: "Monday to Friday, 06:30" });
  await expect(link).toBeVisible();
  await followLink(page, "/w/acme/sql/query:other");
  await copy.click();
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toContainText("SELECT 2");
  await expect(heading(page)).toHaveText("New query");
  await expect(schedule).toBeVisible();
  await expect(link).toHaveCount(0);
});

test("a saved edit is the text a dashboard copies from the query", async ({ page }) => {
  await stubApi(page, editPage());
  await statements(page, {});
  const writes = await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await expect(heading(page)).toHaveText(TITLE);
  await typeSql(page, "SELECT 'edited'");
  await expect.poll(() => writes.length).toBe(1);
  await expect(state(page)).toHaveText("Saved");

  await followLink(page, `${SALES_PAGE}/edit`);
  await page.getByRole("button", { name: "Add a panel" }).first().click();
  const panel = page.getByRole("complementary", { name: "Panel settings" });
  await panel.getByRole("combobox", { name: "Saved query" }).selectOption(NAME);
  await panel.getByRole("button", { name: "SQL", exact: true }).click();
  await expect(panel.getByRole("textbox", { name: "SQL" })).toHaveValue("SELECT 'edited'");
});

for (const who of ["the same person", "another person"])
  test(`after a session ended, ${who} signs in: what was typed is ${who === "the same person" ? "kept" : "gone"}`, async ({
    page,
  }) => {
    const answers: NonNullable<Parameters<typeof stubApi>[1]> = {
      "GET /api/v1/auth/methods": { json: { password: true, passkey: false, oidc: [] } },
      "POST /api/v1/auth/password": { json: { state: "signed_in" } },
    };
    await stubApi(page, answers);
    await statements(page, {});
    await savedQueries(page, { [NAME]: withValues() });
    const editor = page.getByRole("textbox", { name: "SQL statement" });
    const least = page.getByRole("textbox", { name: "least" });
    await page.goto("/w/acme/sql");
    await typeSql(page, "SELECT 'private'");
    await followLink(page, `/w/acme/sql/query:${NAME}`);
    await least.fill("5");

    const out = { status: 401, json: { error: { code: "KRISHIV_UNAUTHENTICATED", message: "x" } } };
    answers[`GET ${WS}/alerts`] = out;
    await followLink(page, "/w/acme/alerts").catch(() => {});
    await expect(page).toHaveURL(/\/login/);
    delete answers[`GET ${WS}/alerts`];
    if (who === "another person") answers["GET /api/v1/me"] = { json: { ...ME, id: "usr_ben" } };
    await page.getByLabel("Email").fill("someone@example.test");
    await page.getByLabel("Password", { exact: true }).fill("a long pass phrase");
    await page.getByRole("button", { name: "Sign in", exact: true }).click();
    await expect(page).toHaveURL(/\/w\/acme\/alerts/);
    await followLink(page, `/w/acme/sql/query:${NAME}`);
    await expect(least).toHaveValue(who === "the same person" ? "5" : "");
    await followLink(page, "/w/acme/sql?from=main.sales.order");
    await expect(editor).toContainText("FROM main.sales.`order`");
    if (who === "the same person") await expect(editor).toContainText("private");
    else await expect(editor).not.toContainText("private");
  });

/** The window shows again long after the last read: the console asks once more who is signed in. */
async function comeBack(page: Page) {
  await page.clock.fastForward(31_000);
  const me = page.waitForResponse((r) => new URL(r.url()).pathname === "/api/v1/me");
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await me;
}

test("another person who signed in in another tab finds nothing of the last one on the open page", async ({ page }) => {
  await page.clock.install({ time: new Date(NOW) });
  const answers: NonNullable<Parameters<typeof stubApi>[1]> = {};
  await stubApi(page, answers);
  await statements(page, {});
  const writes = await savedQueries(page, { [NAME]: withValues() });
  const editor = page.getByRole("textbox", { name: "SQL statement" });
  const least = page.getByRole("textbox", { name: "least" });
  await page.goto("/w/acme/sql");
  await typeSql(page, "SELECT 'private'");
  await actions(page).getByRole("button", { name: "Run", exact: true }).click();
  const rows = page.getByRole("region", { name: "Result rows" });
  await expect(rows).toBeVisible();
  await comeBack(page);
  await expect(editor).toContainText("private");
  answers["GET /api/v1/me"] = { json: { ...ME, id: "usr_ben" } };
  await comeBack(page);
  await expect(editor).not.toContainText("private");
  await expect(rows).toHaveCount(0);
  await expect(editor).not.toHaveAttribute("aria-readonly", "true");

  await followLink(page, `/w/acme/sql/query:${NAME}`);
  await least.fill("5");
  answers["GET /api/v1/me"] = { json: ME };
  await comeBack(page);
  await expect(least).toHaveValue("");
  await expect(editor).toContainText("market.trades");
  expect(writes).toEqual([]);
});

test("nothing can be typed while the console could not learn who is signed in", async ({ page }) => {
  const answers: NonNullable<Parameters<typeof stubApi>[1]> = {
    "GET /api/v1/me": { status: 503, json: { error: { code: "KRISHIV_UNAVAILABLE", message: "x" } } },
  };
  await stubApi(page, answers);
  await statements(page, {});
  await page.goto("/w/acme/sql");
  const editor = page.getByRole("textbox", { name: "SQL statement" });
  const again = page.locator(".sqlx-res").getByRole("button", { name: "Try again" });
  await expect(again).toBeVisible({ timeout: 10_000 });
  await expect(editor).toHaveAttribute("aria-readonly", "true");
  await typeSql(page, "SELECT 'private'");
  await expect(editor).not.toContainText("private");
  answers["GET /api/v1/me"] = { json: { ...ME, id: "usr_ben" } };
  await again.click();
  await expect(again).toHaveCount(0);
  await expect(editor).not.toContainText("private");
  await typeSql(page, "SELECT 1");
  await expect(editor).toContainText("SELECT 1");
});

test("a write that answers late does not put the older text back", async ({ page }) => {
  await stubApi(page, editPage());
  await statements(page, {});
  const held: Record<string, Json> = { [NAME]: saved(NAME, TITLE, SQL) };
  const writes = await savedQueries(page, held);
  const { held: late, open: answer } = gate();
  let first = true;
  await page.route(
    (url) => url.pathname.startsWith(`${WS}/saved-queries/`),
    async (route) => {
      if (route.request().method() !== "PATCH" || !first) return route.fallback();
      first = false;
      const older = (held[NAME] = saved(NAME, TITLE, "SELECT 'older'", 2));
      await late;
      return route.fulfill({ json: older });
    },
  );
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await expect(heading(page)).toHaveText(TITLE);
  await typeSql(page, "SELECT 'older'");
  await expect.poll(() => first).toBe(false);
  // The page asks first, so the link does not lead there yet.
  void followLink(page, "/w/acme/alerts").catch(() => {});
  await page.getByRole("button", { name: "Leave without saving" }).click();
  await expect(page).toHaveURL(/\/alerts/);
  await followLink(page, `/w/acme/sql/query:${NAME}`);
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toContainText("older");
  await typeSql(page, "SELECT 'newer'");
  await expect.poll(() => writes.length).toBe(1);
  await expect(state(page)).toHaveText("Saved");
  const answered = page.waitForResponse((r) => r.request().method() === "PATCH");
  answer();
  await answered;

  await followLink(page, `${SALES_PAGE}/edit`);
  await page.getByRole("button", { name: "Add a panel" }).first().click();
  const panel = page.getByRole("complementary", { name: "Panel settings" });
  await panel.getByRole("combobox", { name: "Saved query" }).selectOption(NAME);
  await panel.getByRole("button", { name: "SQL", exact: true }).click();
  await expect(panel.getByRole("textbox", { name: "SQL" })).toHaveValue("SELECT 'newer'");
});

for (const when of ["made", "still being made"])
  test(`a copy with the same text and another value does not take a job that is ${when}`, async ({ page }) => {
    const stubs = await stubApi(page, { ...SCHEDULING });
    await statements(page, {});
    const other = withValues();
    const [region, least] = (other.document as { parameters: Json[] }).parameters;
    const document = { ...(other.document as Json), title: "Other", parameters: [{ ...region, default: "US" }, least] };
    await savedQueries(page, {
      [NAME]: { ...withValues(), privileges: ["READ"] },
      other: { ...other, id: "sqry_other", name: "other", document, privileges: ["READ"] },
    });
    const { held, open: answer } = gate();
    let asked = 0;
    await page.route(
      (url) => url.pathname === `${WS}/jobs`,
      async (route) => {
        if (route.request().method() !== "POST") return route.fallback();
        asked++;
        if (when !== "made") await held;
        return route.fallback();
      },
    );
    const copy = state(page).getByRole("button", { name: "Copy to edit" });
    const field = page.getByRole("textbox", { name: "least" });
    await page.goto(`/w/acme/sql/query:${NAME}`);
    await field.fill("5");
    await copy.click();
    await expect(heading(page)).toHaveText("New query");
    const schedule = actions(page).getByRole("button", { name: "Schedule" });
    await schedule.click();
    const dialog = page.getByRole("dialog");
    await dialog.getByRole("textbox", { name: "Name" }).fill(NAME);
    await dialog.getByRole("combobox", { name: "Table" }).fill(TABLE);
    await dialog.getByRole("button", { name: "Schedule" }).click();
    await expect.poll(() => asked).toBe(1);
    const link = page.getByRole("link", { name: "Monday to Friday, 06:30" });
    if (when === "made") await expect(link).toBeVisible();
    else await page.keyboard.press("Escape");
    await expect(dialog).toHaveCount(0);

    await followLink(page, "/w/acme/sql/query:other");
    await field.fill("5");
    await copy.click();
    await expect(heading(page)).toHaveText("New query");
    await expect(page.getByRole("textbox", { name: "region" })).toHaveValue("US");
    const answered = page.waitForResponse((r) => r.request().method() === "POST" && r.url().endsWith("/jobs"));
    answer();
    if (when !== "made") await answered;
    else answered.catch(() => {});
    await expect(schedule).toBeVisible();
    await expect(link).toHaveCount(0);
    if (when !== "made") {
      // Nor does it once it is saved under a name.
      await actions(page).getByRole("button", { name: "Save", exact: true }).click();
      await dialog.getByRole("textbox", { name: "Name" }).fill("Mine");
      await dialog.getByRole("button", { name: "Save", exact: true }).click();
      await expect(heading(page)).toHaveText("Mine");
      await expect(schedule).toBeVisible();
      await expect(link).toHaveCount(0);
    }
    expect(stubs.sent.filter((s) => s.path === `${WS}/jobs` && s.method === "POST")).toHaveLength(1);
  });

test("a schedule answered after a later new query was saved does not go with that one", async ({ page }) => {
  await stubApi(page, { ...SCHEDULING });
  await statements(page, {});
  await savedQueries(page, { [NAME]: { ...withValues(), privileges: ["READ"] } });
  const { held, open: answer } = gate();
  let asked = 0;
  await page.route(
    (url) => url.pathname === `${WS}/jobs`,
    async (route) => {
      if (route.request().method() !== "POST") return route.fallback();
      asked++;
      await held;
      return route.fallback();
    },
  );
  await page.goto("/w/acme/sql");
  await expect(heading(page)).toHaveText("New query");
  const schedule = actions(page).getByRole("button", { name: "Schedule" });
  await schedule.click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("textbox", { name: "Name" }).fill(NAME);
  await dialog.getByRole("radio", { name: "Only check" }).check();
  await dialog.getByRole("button", { name: "Schedule" }).click();
  await expect.poll(() => asked).toBe(1);
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);

  await followLink(page, `/w/acme/sql/query:${NAME}`);
  await state(page).getByRole("button", { name: "Copy to edit" }).click();
  await expect(heading(page)).toHaveText("New query");
  await actions(page).getByRole("button", { name: "Save", exact: true }).click();
  await dialog.getByRole("textbox", { name: "Name" }).fill("Mine");
  await dialog.getByRole("button", { name: "Save", exact: true }).click();
  await expect(heading(page)).toHaveText("Mine");
  const answered = page.waitForResponse((r) => r.request().method() === "POST" && r.url().endsWith("/jobs"));
  answer();
  await answered;
  // One more round of the page: the late answer has been taken by then.
  await page.evaluate(() => new Promise((r) => setTimeout(r, 500)));
  await expect(schedule).toBeVisible();
  await expect(page.getByRole("link", { name: "Monday to Friday, 06:30" })).toHaveCount(0);
});

/** Holds the answers of one kind of request until the returned call; counts what was asked. */
async function hold(page: Page, method: string, path: string) {
  const { held, open: answer } = gate();
  const count = { asked: 0 };
  await page.route(
    (url) => url.pathname === path,
    async (route) => {
      if (route.request().method() !== method) return route.fallback();
      count.asked++;
      await held;
      return route.fallback();
    },
  );
  return { count, answer };
}

test("a save or a schedule cancelled while the console asks who is signed in sends nothing", async ({ page }) => {
  await stubApi(page);
  await statements(page, {});
  const writes = await savedQueries(page, {});
  await page.goto("/w/acme/sql");
  await typeSql(page, "SELECT 1");
  const jobs = await hold(page, "POST", `${WS}/jobs`);
  jobs.answer();
  const dialog = page.getByRole("dialog");
  for (const what of ["Save", "Schedule"]) {
    const me = await hold(page, "GET", "/api/v1/me");
    await actions(page).getByRole("button", { name: what, exact: true }).click();
    await dialog.getByRole("textbox", { name: "Name" }).fill(NAME);
    if (what === "Schedule") await dialog.getByRole("radio", { name: "Only check" }).check();
    // The window may have asked for itself when it opened.
    const before = me.count.asked;
    await dialog.getByRole("button", { name: what, exact: true }).click();
    await expect.poll(() => me.count.asked).toBeGreaterThan(before);
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(dialog).toHaveCount(0);
    me.answer();
    await settle(page);
  }
  expect(writes).toEqual([]);
  expect(jobs.count.asked).toBe(0);
});

for (const who of ["the same person", "another person"])
  test(`a schedule sent before the computes are known, with ${who} signed in`, async ({ page }) => {
    const items = COMPUTES.items.filter((c) => c.name === "etl-m").map((c) => ({ ...c, start_refusal: null }));
    const overrides: Overrides = { [`GET ${WS}/computes`]: { json: { items } } };
    await stubApi(page, overrides);
    await statements(page, {});
    await savedQueries(page, {});
    await page.goto("/w/acme/sql");
    await typeSql(page, "SELECT 1");
    const computes = await hold(page, "GET", `${WS}/computes`);
    const jobs: unknown[] = [];
    await page.route(
      (url) => url.pathname === `${WS}/jobs`,
      (route) => {
        if (route.request().method() !== "POST") return route.fallback();
        jobs.push(route.request().postDataJSON());
        return route.fulfill({ status: 201, json: { id: "job_1", name: NAME } });
      },
    );
    await actions(page).getByRole("button", { name: "Schedule", exact: true }).click();
    const dialog = page.getByRole("dialog");
    await dialog.getByRole("textbox", { name: "Name" }).fill(NAME);
    await dialog.getByRole("radio", { name: "Only check" }).check();
    await dialog.getByRole("button", { name: "Schedule", exact: true }).click();
    await expect.poll(() => computes.count.asked).toBeGreaterThan(0);
    await settle(page);
    expect(jobs).toEqual([]);
    const me = await hold(page, "GET", "/api/v1/me");
    me.answer();
    if (who === "another person") overrides["GET /api/v1/me"] = { json: { ...ME, id: "usr_ben", name: "Ben Ito" } };
    computes.answer();
    await expect.poll(() => me.count.asked).toBeGreaterThan(0);
    await settle(page);
    if (who === "another person") expect(jobs).toEqual([]);
    else expect(jobs).toMatchObject([{ name: NAME, definition: { compute: "shared:etl-m" } }]);
  });

for (const how of ["Cancel", "Escape"]) {
  for (const what of ["Save", "Schedule"]) {
    test(`${what}: ${how} holds at once, before the browser says the window is closed`, async ({ page }) => {
      await stubApi(page);
      await statements(page, {});
      const writes = await savedQueries(page, {});
      const jobs = await hold(page, "POST", `${WS}/jobs`);
      jobs.answer();
      await page.goto("/w/acme/sql");
      await typeSql(page, "SELECT 1");
      // The window's `close` event never comes to the page here, as if it were still on its way.
      await page.evaluate(() => addEventListener("close", (e) => e.stopImmediatePropagation(), { capture: true }));
      const me = await hold(page, "GET", "/api/v1/me");
      await actions(page).getByRole("button", { name: what, exact: true }).click();
      const dialog = page.getByRole("dialog");
      await dialog.getByRole("textbox", { name: "Name" }).fill(NAME);
      if (what === "Schedule") await dialog.getByRole("radio", { name: "Only check" }).check();
      const before = me.count.asked;
      await dialog.getByRole("button", { name: what, exact: true }).click();
      await expect.poll(() => me.count.asked).toBeGreaterThan(before);
      if (how === "Cancel") await dialog.getByRole("button", { name: "Cancel" }).click();
      else await page.keyboard.press("Escape");
      await expect(dialog).toHaveCount(0);
      me.answer();
      await settle(page);
      expect(writes).toEqual([]);
      expect(jobs.count.asked).toBe(0);
    });
  }
}

for (const [from, path] of [
  ["the menu", "/api/v1/auth/sign-out"],
  ["the profile", "/api/v1/me/sessions:revoke-all"],
] as const) {
  test(`signing out from ${from} asks about an unsaved query first, and nothing holds the page after it`, async ({
    page,
  }) => {
    const stubs = await stubApi(page);
    await statements(page, {});
    const posts = () => stubs.sent.filter((s) => s.method === "POST" && s.path === path).length;
    const asked: string[] = [];
    let yes = false;
    page.on("dialog", (d) => {
      asked.push(d.type());
      void (yes ? d.accept() : d.dismiss());
    });
    await page.goto("/w/acme/sql");
    await typeSql(page, "SELECT 'kept here only'");
    await followLink(page, from === "the menu" ? "/me/tokens" : "/me");
    await expect(page.getByRole("textbox", { name: "SQL statement" })).toHaveCount(0);
    const signOut = async () => {
      if (from === "the menu") {
        const item = page.getByRole("menuitem", { name: "Sign out", exact: true });
        // The menu stays open when the person chose to stay.
        if (!(await item.isVisible())) await page.getByRole("button", { name: /^Signed in as Asha Rao/ }).click();
        await item.click();
        return;
      }
      const sure = page.getByRole("dialog", { name: "Sign out everywhere?" });
      if (!(await sure.isVisible()))
        await page
          .getByRole("region", { name: "Where you are signed in" })
          .getByRole("button", { name: "Sign out everywhere" })
          .click();
      await sure.getByRole("button", { name: "Sign out everywhere" }).click();
    };
    await signOut();
    await expect.poll(() => asked).toEqual(["confirm"]);
    await settle(page);
    expect(posts()).toBe(0);
    yes = true;
    await signOut();
    await expect(page).toHaveURL(/\/login$/);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Sign in");
    expect(posts()).toBe(1);
    // No question of the browser: the session is over, and the page must go.
    expect(asked).toEqual(["confirm", "confirm"]);
  });
}

test("an open window cannot be used while the command palette signs the person out", async ({ page }) => {
  await stubApi(page);
  await statements(page, {});
  const writes = await savedQueries(page, {});
  page.on("dialog", (d) => void d.accept());
  const { held, open: answer } = gate();
  let asked = 0;
  await page.route("**/api/v1/auth/sign-out", async (route) => {
    asked++;
    await held;
    await route.fulfill({ status: 500, json: { error: { code: "internal", message: "failed" } } });
  });
  await page.goto("/w/acme/sql");
  await typeSql(page, SQL);
  await actions(page).getByRole("button", { name: "Save", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Save the query" });
  await dialog.getByRole("textbox", { name: "Name" }).fill(TITLE);
  const go = await dialog.locator("footer .k-btn--primary").boundingBox();
  await page.keyboard.press("Control+k");
  await page.getByRole("combobox").fill("Sign out");
  await page.getByRole("option", { name: "Sign out", exact: true }).click();
  await expect.poll(() => asked).toBe(1);
  await page.mouse.click((go?.x ?? 0) + (go?.width ?? 0) / 2, (go?.y ?? 0) + (go?.height ?? 0) / 2);
  await settle(page);
  expect(writes).toEqual([]);
  // Nor one that opens only now.
  await page.evaluate(() => {
    const late = document.createElement("dialog");
    late.id = "late";
    const go = late.appendChild(document.createElement("button"));
    go.textContent = "Deploy";
    go.addEventListener("click", () => late.close("used"));
    document.body.append(late);
    late.showModal();
  });
  const late = page.locator("#late");
  await late.getByRole("button", { name: "Deploy", includeHidden: true }).click({ force: true });
  await page.keyboard.press("Enter");
  await settle(page);
  await expect(late).toBeVisible();
  // Still signed in: the window is as it was, and saves.
  answer();
  await expect(page.locator("body")).toHaveJSProperty("inert", false);
  await late.evaluate((d) => d.remove());
  await expect(dialog.getByRole("textbox", { name: "Name" })).toHaveValue(TITLE);
  await dialog.locator("footer .k-btn--primary").click();
  await expect.poll(() => writes.length).toBe(1);
});

test("the browser asks before it drops a new query that no file holds, whatever page shows", async ({ page }) => {
  await stubApi(page);
  await statements(page, {});
  const asks = () =>
    page.evaluate(() => {
      const leaving = new Event("beforeunload", { cancelable: true });
      dispatchEvent(leaving);
      return leaving.defaultPrevented;
    });
  await page.goto("/w/acme/sql");
  await expect(heading(page)).toHaveText("New query");
  expect(await asks()).toBe(false);
  await typeSql(page, "SELECT 'kept here only'");
  await expect.poll(asks).toBe(true);
  await followLink(page, "/w/acme/queries");
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toHaveCount(0);
  expect(await asks()).toBe(true);
});

/** One more round of the page: a late answer has been taken by then. */
const settle = (page: Page) => page.evaluate(() => new Promise((r) => setTimeout(r, 500)));

/** Asks for a schedule that only checks, and closes its window before the answer. */
async function askSchedule(page: Page, count: { asked: number }) {
  await actions(page).getByRole("button", { name: "Schedule" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("textbox", { name: "Name" }).fill(NAME);
  await dialog.getByRole("radio", { name: "Only check" }).check();
  await dialog.getByRole("button", { name: "Schedule" }).click();
  await expect.poll(() => count.asked).toBe(1);
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
}

test("a save does not try another name for the person who signed in in another tab meanwhile", async ({ page }) => {
  const answers: NonNullable<Parameters<typeof stubApi>[1]> = {};
  await stubApi(page, answers);
  await statements(page, {});
  const { held, open: answer } = gate();
  const writes = await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) }, held);
  await page.goto("/w/acme/sql");
  await expect(heading(page)).toHaveText("New query");
  await sendSave(page, writes);
  answers["GET /api/v1/me"] = { json: { ...ME, id: "usr_ben" } };
  answer();
  await expect(page.getByRole("textbox", { name: "SQL statement" })).not.toContainText("market.trades");
  await settle(page);
  expect(writes).toHaveLength(1);
});

test("a save is not made for the person who signed in while its workspace was looked up", async ({ page }) => {
  const answers: NonNullable<Parameters<typeof stubApi>[1]> = {};
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page, answers);
  await statements(page, {});
  const writes = await savedQueries(page, {});
  await page.goto("/w/acme/sql");
  await typeSql(page, SQL);
  // After a 404 the name is looked up anew, as the window opens.
  const gone = (url: URL) => url.pathname === `${WS}/statements`;
  await page.route(gone, (route) =>
    route.fulfill({ status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } } }),
  );
  const { held, open: answer } = gate();
  let asked = 0;
  await page.route(
    (url) => url.pathname === "/api/v1/org/workspaces",
    async (route) => {
      asked++;
      await held;
      return route.fallback();
    },
  );
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
  const refused = page.waitForResponse((r) => gone(new URL(r.url())) && r.status() === 404);
  await actions(page).getByRole("button", { name: "Run", exact: true }).click();
  await refused;
  await actions(page).getByRole("button", { name: "Save", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("textbox", { name: "Name" }).fill(TITLE);
  await expect.poll(() => asked).toBe(1);
  await dialog.getByRole("button", { name: "Save", exact: true }).click();
  // The page learns of the other person while the look-up is on its way.
  answers["GET /api/v1/me"] = { json: { ...ME, id: "usr_ben" } };
  const read = page.waitForResponse((r) => new URL(r.url()).pathname === "/api/v1/me");
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60 * 60_000));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await read;
  await expect(page.getByRole("textbox", { name: "SQL statement" })).not.toContainText("market.trades");
  answer();
  await settle(page);
  expect(writes).toEqual([]);
});

test("an edit that waits to be saved is not written for the person who signed in in another tab", async ({ page }) => {
  const answers: NonNullable<Parameters<typeof stubApi>[1]> = {};
  await stubApi(page, answers);
  await statements(page, {});
  const writes = await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await expect(heading(page)).toHaveText(TITLE);
  const editor = page.getByRole("textbox", { name: "SQL statement" });
  answers["GET /api/v1/me"] = { json: { ...ME, id: "usr_ben" } };
  await typeSql(page, "SELECT 'private'");
  await expect(editor).toContainText("private");
  await expect(editor).not.toContainText("private");
  await settle(page);
  expect(writes).toEqual([]);
});

test("a session that ends while an edit waits to be saved holds the page once, and sign-in can be reached", async ({
  page,
}) => {
  const answers: NonNullable<Parameters<typeof stubApi>[1]> = {
    "GET /api/v1/auth/methods": { json: { password: true, passkey: false, oidc: [] } },
  };
  const stubs = await stubApi(page, answers);
  await statements(page, {});
  const writes = await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await expect(heading(page)).toHaveText(TITLE);
  answers["GET /api/v1/me"] = { status: 401, json: { error: { code: "KRISHIV_UNAUTHENTICATED", message: "x" } } };
  const asked = () => stubs.sent.filter((s) => s.path === "/api/v1/me").length;
  const before = asked();
  await typeSql(page, "SELECT 'not stored'");
  const leave = page.getByRole("button", { name: "Leave without saving" });
  await expect(leave).toBeVisible();
  await settle(page);
  // The text can still be copied, and the page does not ask again and again who is signed in.
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toContainText("not stored");
  expect(asked() - before).toBeLessThan(4);
  await leave.click();
  await expect(page).toHaveURL(/\/login/);
  await expect(page.getByLabel("Email")).toBeVisible();
  expect(writes).toEqual([]);
});

test("a late answer of a write does not take the place of a later query with that name", async ({ page }) => {
  await stubApi(page, editPage());
  await statements(page, {});
  const queries: Record<string, Json> = { [NAME]: saved(NAME, TITLE, SQL) };
  await savedQueries(page, queries);
  const { held, open: answer } = gate();
  let asked = false;
  await page.route(
    (url) => url.pathname.startsWith(`${WS}/saved-queries/`),
    async (route) => {
      if (route.request().method() !== "PATCH") return route.fallback();
      asked = true;
      await held;
      return route.fulfill({ json: saved(NAME, TITLE, "SELECT 'gone'", 9) });
    },
  );
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await expect(heading(page)).toHaveText(TITLE);
  await typeSql(page, "SELECT 'gone'");
  await expect.poll(() => asked).toBe(true);
  queries[NAME] = { ...saved(NAME, "The later one", "SELECT 'later'"), id: "sqry_later" };
  void followLink(page, "/w/acme/alerts").catch(() => {});
  await page.getByRole("button", { name: "Leave without saving" }).click();
  await expect(page).toHaveURL(/\/alerts/);
  await followLink(page, `/w/acme/sql/query:${NAME}`);
  await expect(heading(page)).toHaveText("The later one");
  const answered = page.waitForResponse((r) => r.request().method() === "PATCH");
  answer();
  await answered;
  await settle(page);

  await followLink(page, `${SALES_PAGE}/edit`);
  await page.getByRole("button", { name: "Add a panel" }).first().click();
  const panel = page.getByRole("complementary", { name: "Panel settings" });
  await panel.getByRole("combobox", { name: "Saved query" }).selectOption(NAME);
  await panel.getByRole("button", { name: "SQL", exact: true }).click();
  await expect(panel.getByRole("textbox", { name: "SQL" })).toHaveValue("SELECT 'later'");
});

test("no job is made for the person who signed in in another tab during the look-up of its table", async ({ page }) => {
  const answers = { ...SCHEDULING };
  const stubs = await stubApi(page, answers);
  await statements(page, {});
  await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
  const { count, answer } = await hold(page, "GET", `${WS}/lookup`);
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await expect(heading(page)).toHaveText(TITLE);
  await actions(page).getByRole("button", { name: "Schedule" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("combobox", { name: "Table" }).fill(TABLE);
  await dialog.getByRole("button", { name: "Schedule" }).click();
  await expect.poll(() => count.asked).toBeGreaterThan(0);
  answers["GET /api/v1/me"] = { json: { ...ME, id: "usr_ben" } };
  const me = page.waitForResponse((r) => new URL(r.url()).pathname === "/api/v1/me");
  answer();
  await me;
  await settle(page);
  expect(stubs.sent.filter((s) => s.path === `${WS}/jobs` && s.method === "POST")).toEqual([]);
});

test("a schedule answered after another query got the name is not that one's", async ({ page }) => {
  await stubApi(page, { ...SCHEDULING });
  await statements(page, {});
  const queries: Record<string, Json> = { [NAME]: saved(NAME, TITLE, SQL) };
  await savedQueries(page, queries);
  const { count, answer } = await hold(page, "POST", `${WS}/jobs`);
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await expect(heading(page)).toHaveText(TITLE);
  await askSchedule(page, count);
  queries[NAME] = { ...saved(NAME, "The later one", "SELECT 2"), id: "sqry_later" };
  await followLink(page, "/w/acme/sql");
  await expect(heading(page)).toHaveText("New query");
  await followLink(page, `/w/acme/sql/query:${NAME}`);
  await expect(heading(page)).toHaveText("The later one");
  answer();
  await settle(page);
  const schedule = actions(page).getByRole("button", { name: "Schedule" });
  await expect(schedule).toBeVisible();
  await page.reload();
  await expect(heading(page)).toHaveText("The later one");
  await expect(schedule).toBeVisible();
  await expect(state(page).getByRole("link", { name: "Monday to Friday, 06:30" })).toHaveCount(0);
});

test("a second schedule does not forget the first when the browser stores nothing", async ({ page }) => {
  await page.addInitScript(() => {
    const set = Storage.prototype.setItem;
    Storage.prototype.setItem = function (key: string, value: string) {
      if (key.startsWith("krishiv.sqlJobs.")) throw new DOMException("full", "QuotaExceededError");
      set.call(this, key, value);
    };
  });
  await stubApi(page, { ...SCHEDULING });
  await statements(page, {});
  await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL), other: saved("other", "Other", "SELECT 2") });
  const link = state(page).getByRole("link", { name: "Monday to Friday, 06:30" });
  const dialog = page.getByRole("dialog");
  await page.goto(`/w/acme/sql/query:${NAME}`);
  for (const title of [TITLE, "Other"]) {
    if (title === "Other") await followLink(page, "/w/acme/sql/query:other");
    await expect(heading(page)).toHaveText(title);
    await actions(page).getByRole("button", { name: "Schedule" }).click();
    await dialog.getByRole("radio", { name: "Only check" }).check();
    await dialog.getByRole("button", { name: "Schedule" }).click();
    await expect(link).toBeVisible();
  }
  await followLink(page, `/w/acme/sql/query:${NAME}`);
  await expect(heading(page)).toHaveText(TITLE);
  await expect(link).toBeVisible();
});

test("a schedule answered after the new query was left and opened again is shown there", async ({ page }) => {
  await stubApi(page, { ...SCHEDULING });
  await statements(page, {});
  const { count, answer } = await hold(page, "POST", `${WS}/jobs`);
  await page.goto("/w/acme/sql");
  await expect(heading(page)).toHaveText("New query");
  await askSchedule(page, count);
  await followLink(page, "/w/acme/alerts");
  await followLink(page, "/w/acme/sql");
  await expect(heading(page)).toHaveText("New query");
  const schedule = actions(page).getByRole("button", { name: "Schedule" });
  await expect(schedule).toBeVisible();
  answer();
  await expect(state(page).getByRole("link", { name: "Monday to Friday, 06:30" })).toBeVisible();
  await expect(schedule).toHaveCount(0);
});

test("a schedule answered after its new query was left, opened again and saved belongs to the saved one", async ({
  page,
}) => {
  await stubApi(page, { ...SCHEDULING });
  await statements(page, {});
  const writes = await savedQueries(page, {});
  const { count, answer } = await hold(page, "POST", `${WS}/jobs`);
  await page.goto("/w/acme/sql");
  await expect(heading(page)).toHaveText("New query");
  await typeSql(page, SQL);
  await askSchedule(page, count);
  await followLink(page, "/w/acme/alerts");
  await followLink(page, "/w/acme/sql");
  await expect(heading(page)).toHaveText("New query");
  await sendSave(page, writes);
  await expect(heading(page)).toHaveText(TITLE);
  answer();
  await expect(state(page).getByRole("link", { name: "Monday to Friday, 06:30" })).toBeVisible();
  await expect(actions(page).getByRole("button", { name: "Schedule" })).toHaveCount(0);
});

test("a query does not run for the person who signed in in another tab", async ({ page }) => {
  const answers: NonNullable<Parameters<typeof stubApi>[1]> = {};
  const stubs = await stubApi(page, answers);
  await statements(page, {});
  await savedQueries(page, { [NAME]: withValues() });
  const { count, answer } = await hold(page, "POST", `${WS}/statements`);
  answer();
  await page.goto(`/w/acme/sql/query:${NAME}`);
  await page.getByRole("textbox", { name: "least" }).fill("5");
  await stubs.settled();
  answers["GET /api/v1/me"] = { json: { ...ME, id: "usr_ben" } };
  await page.getByRole("button", { name: /^Run/ }).click();
  await expect(page.getByRole("textbox", { name: "least" })).not.toHaveValue("5");
  await settle(page);
  expect(count.asked).toBe(0);
});

for (const width of [390, 1440])
  test(`changes to a query that a project manages can be kept as a copy, at ${width} px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    await stubApi(page);
    await statements(page, {});
    const writes = await savedQueries(page, { [NAME]: saved(NAME, TITLE, SQL) });
    await page.route(
      (url) => url.pathname.startsWith(`${WS}/saved-queries/`),
      (route) =>
        route.request().method() === "PATCH"
          ? route.fulfill({
              status: 409,
              json: { error: { code: "conflict", class: "KRISHIV_OBJECT_MANAGED_BY_PROJECT", message: "managed" } },
            })
          : route.fallback(),
    );
    await page.goto(`/w/acme/sql/query:${NAME}`);
    await expect(heading(page)).toHaveText(TITLE);
    await typeSql(page, "SELECT 9");
    const problem = page.getByRole("alert", { name: "A project manages this query" });
    await expect(problem).toBeVisible();
    await expect(page.getByRole("button", { name: "Save again" })).toHaveCount(0);
    await problem.getByRole("button", { name: "Save mine as a copy" }).click();
    await expect(heading(page)).toHaveText(`${TITLE} (copy)`);
    await expect(problem).toHaveCount(0);
    expect(writes.map((w) => [w.method, (w.body.document as { sql: string }).sql])).toEqual([["POST", "SELECT 9"]]);
  });
