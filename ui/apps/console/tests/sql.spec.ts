// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// SQL editor (UI1-5a): a query to rows; the selection runs alone; cancel reaches the API within 1 s of the click; an
// engine error names its class, SQLSTATE and line, and marks the line; an expired result offers Run again; a person
// without a compute cannot run; the grid reads the next page near the end; UI1-5b: a finished run
// shows its cost; a truncated result says so; a statement whose compute failed says why it waits.
import { expect, test, type Page, type Route } from "@playwright/test";
import { COMPUTES, NOW, OBJECT_ORDER, queryRow, SCHEMAS, stubApi, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

type Json = Record<string, unknown>;
const WS = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const STATEMENTS = /\/api\/v1\/w\/ws_01jde6x3rgf8xsrbaebxn7q37a\/statements(\/[^/:]+)?(\/result|:cancel)?$/;

const statement = (state: string, extra: Json = {}): Json => ({
  id: "st-1",
  state,
  compute: "default",
  submitted_at: NOW,
  ...extra,
});
const COLUMNS = [
  { name: "device_id", type: "string" },
  { name: "region", type: "string" },
  { name: "late_readings", type: "bigint" },
];
const ROWS = [
  ["dev-04417", "eu-west", "312"],
  ["dev-07730", null, "201"],
  ["dev-03302", "ap-south", "9223372036854775807"],
];

/**
 * The statement routes with a script: `state()` answers the statement's reads (the test moves it on), `run`,
 * `cancel` and `result` answer their calls; every call is kept for the test to check.
 */
type Script = {
  run?: () => Json;
  /** The run's POST is refused with this. */
  refuse?: { status: number; json: Json };
  state?: () => Json;
  cancel?: () => Json;
  result?: (token: string | null) => { status?: number; json: Json };
  /** The run's POST answers only once this settles (a submission still on its way). */
  holdRun?: Promise<void>;
};

async function statements(page: Page, script: Script) {
  const calls: { method: string; path: string; body?: Json; headers: Record<string, string>; at: number }[] = [];
  await page.route(
    (url) => STATEMENTS.test(url.pathname),
    async (route: Route) => {
      const req = route.request();
      const url = new URL(req.url());
      const body = req.postData() ? (JSON.parse(req.postData() ?? "{}") as Json) : undefined;
      calls.push({
        method: req.method(),
        path: url.pathname + url.search,
        body,
        headers: req.headers(),
        at: Date.now(),
      });
      const [, id, verb] = STATEMENTS.exec(url.pathname) ?? [];
      if (req.method() === "POST" && !id) {
        if (script.holdRun) await script.holdRun;
        if (script.refuse) return route.fulfill(script.refuse);
        return route.fulfill({ json: script.run?.() ?? statement("running") });
      }
      if (req.method() === "POST" && verb === ":cancel")
        return route.fulfill({ json: script.cancel?.() ?? statement("cancelled") });
      if (verb === "/result") {
        const r = script.result?.(url.searchParams.get("page_token")) ?? { json: { columns: COLUMNS, rows: ROWS } };
        return route.fulfill({ status: r.status ?? 200, json: r.json });
      }
      return route.fulfill({ json: script.state?.() ?? statement("succeeded", { row_count: 3, elapsed_ms: 1400 }) });
    },
  );
  return calls;
}

/** Opens the editor; the statement routes are registered after the stubs, so they answer first (Playwright tries
 * the newest route first). Returns the statement calls. */
async function open(page: Page, script: Script = {}, overrides: Overrides = {}) {
  const stubs = await stubApi(page, overrides);
  const calls = await statements(page, script);
  await page.goto("/w/acme/sql");
  await stubs.settled();
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toBeVisible();
  return calls;
}

async function typeSql(page: Page, text: string) {
  const editor = page.getByRole("textbox", { name: "SQL statement" });
  await editor.click();
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.insertText(text);
}

test("a query runs on the picked compute and its rows show in the grid", async ({ page }) => {
  const calls = await open(page);
  await expect(
    page.getByRole("toolbar", { name: "Query actions" }).getByRole("button", { name: /default/ }),
  ).toBeVisible();
  await typeSql(page, "SELECT * FROM samples.fleet.devices");
  await page.keyboard.press("ControlOrMeta+Enter");

  const grid = page.getByRole("region", { name: "Result rows" });
  await expect(grid.getByRole("row")).toHaveCount(4);
  await expect(grid.getByRole("columnheader")).toHaveText([
    "#",
    "device_idstring",
    "regionstring",
    "late_readingsbigint",
  ]);
  await expect(grid.getByRole("row").nth(3).getByRole("cell")).toHaveText([
    "3",
    "dev-03302",
    "ap-south",
    "9223372036854775807",
  ]);
  await expect(grid.getByRole("row").nth(2).getByRole("cell").nth(2)).toHaveText("null");
  await expect(page.getByText("3 rows in 1.4 s.")).toBeVisible();

  const run = calls.find((c) => c.method === "POST");
  expect(run?.body).toEqual({ text: "SELECT * FROM samples.fleet.devices", compute: "default", wait_timeout: 0 });
  expect(run?.headers["idempotency-key"]).toMatch(/^[0-9a-f-]{36}$/);
  const read = calls.find((c) => c.path.startsWith("/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-1/result"));
  expect(read?.headers["accept"]).toBe("application/json");
});

test("with text selected, Run sends only the selection", async ({ page }) => {
  const calls = await open(page);
  await typeSql(page, "SELECT 1;\nSELECT 2");
  await page.keyboard.press("Shift+Home");
  const runButton = page.getByRole("button", { name: "Run selection" });
  await expect(runButton).toBeVisible();
  await runButton.click();
  await expect(page.getByRole("region", { name: "Result rows" })).toBeVisible();
  expect(calls.find((c) => c.method === "POST")?.body?.text).toBe("SELECT 2");
});

test("Cancel reaches the API within 1 s and the run ends cancelled", async ({ page }) => {
  let state = statement("running", { stage: "Reading samples.fleet.readings" });
  const calls = await open(page, {
    state: () => state,
    cancel: () => (state = statement("cancelled")),
  });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByRole("status").getByText("Reading samples.fleet.readings")).toBeVisible();
  const cancel = page.getByRole("button", { name: "Cancel" });
  const clicked = Date.now();
  await cancel.click();
  await expect(page.getByText("The statement was cancelled before it finished.")).toBeVisible();
  const sent = calls.find((c) => c.path.endsWith(":cancel"));
  expect(sent).toBeDefined();
  expect((sent?.at ?? Infinity) - clicked).toBeLessThan(1000);
  await expect(page.getByRole("button", { name: "Run", exact: true })).toBeEnabled();
});

test("a starting compute is named with its start time", async ({ page }) => {
  await open(page, { state: () => statement("pending", { compute_start_seconds: 20 }) });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByRole("status").getByText("Starting default, about 20 s")).toBeVisible();
});

const computesWith = (extra: Json): Overrides => ({
  [`GET ${WS}/computes`]: {
    json: { ...COMPUTES, items: COMPUTES.items.map((c) => (c.name === "default" ? { ...c, ...extra } : c)) },
  },
});

test("a statement that waits for a failed compute says so, with the reason, on every screen", async ({ page }) => {
  test.setTimeout(90_000);
  const lines = Array.from({ length: 12 }, (_, i) => `engine line ${i + 1}: listening on 0.0.0.0:15002`);
  const message = [...lines, `cannot open /var/lib/${"warehouse-".repeat(20)}data`].join("\n");
  await open(
    page,
    { run: () => statement("pending"), state: () => statement("pending", { compute_start_seconds: 20 }) },
    computesWith({ state: "failed", last_failure: { reason: "start_failed", message, at: NOW } }),
  );
  await page.getByRole("button", { name: "Run", exact: true }).click();
  const part = page.locator(".sqlx-res");
  await expect(part.getByRole("status")).toContainText("The compute default failed. The statement still waits for it.");
  await expect(part.getByRole("status")).not.toContainText("engine line");
  await expect(part.locator(".k-badge")).toHaveText("Failed");
  await expect(part.getByText("Starting default")).toHaveCount(0);
  await expect(part.getByRole("progressbar")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Cancel", exact: true })).toBeVisible();
  await fitsEverywhere(page, part);
  // The end of a long reason can be reached on a small screen.
  await page.setViewportSize({ width: 390, height: 844 });
  const why = part.locator(".sqlx-why");
  await expect(why).toContainText("engine line 12");
  await why.evaluate((el) => el.scrollIntoView({ block: "end" }));
  await expect.poll(() => why.evaluate((el) => el.getBoundingClientRect().bottom <= window.innerHeight + 1)).toBe(true);
});

test("a statement whose compute restarts after a failure says so and keeps its progress bar", async ({ page }) => {
  await open(
    page,
    { run: () => statement("pending"), state: () => statement("pending") },
    computesWith({ state: "failed_restarting", last_failure: { reason: "crashed", message: null, at: NOW } }),
  );
  await page.getByRole("button", { name: "Run", exact: true }).click();
  const part = page.locator(".sqlx-res");
  await expect(part.getByRole("status")).toContainText("The compute default failed and is restarting.");
  await expect(part.getByText("Reason: crashed")).toBeVisible();
  await expect(part.getByRole("progressbar")).toBeVisible();
});

test("a failed catalog read shows its text, Try again and the whole support id", async ({ page }) => {
  test.setTimeout(90_000);
  const id = "4bf92f3577b34da6a3ce929d0e0e4736";
  await open(
    page,
    {},
    {
      [`GET ${WS}/catalogs`]: {
        status: 503,
        json: { error: { code: "KRISHIV_UNAVAILABLE", message: "The catalog is not available.", support_id: id } },
      },
    },
  );
  // A tree without rows is announced as a group, never as an empty tree.
  await expect(page.getByRole("tree")).toHaveCount(0);
  const row = page.locator(".k-tree-note.err");
  await expect(row).toContainText("This list did not load.");
  await expect(row.getByRole("button").first()).toHaveText("Try again");
  const text = row.getByText(id);
  await expect(text).toBeVisible();
  await fitsEverywhere(page, row, { from: 1024 });
  await page.setViewportSize({ width: 1440, height: 900 });
  const pane = await row.boundingBox();
  const retry = await row.getByRole("button").first().boundingBox();
  const code = await text.boundingBox();
  if (!pane || !retry || !code) throw new Error("the row is not on the page");
  expect(code.y).toBeGreaterThanOrEqual(retry.y + retry.height);
  expect(code.x + code.width).toBeLessThanOrEqual(pane.x + pane.width);
});

test("without a catalog the tree says who to ask", async ({ page }) => {
  await open(page, {}, { [`GET ${WS}/catalogs`]: { json: { items: [] } } });
  const note = page.locator(".k-tree-note");
  await expect(note).toHaveText("No catalogs are shared with you. Ask your admin for access.");
  await fitsEverywhere(page, note, { from: 1024 });
});

test("under 1024 px the catalog is a drawer: it opens from its button, and Insert closes it", async ({ page }) => {
  await page.setViewportSize({ width: 768, height: 1024 });
  await open(page);
  const button = page.getByRole("button", { name: "Catalog", exact: true });
  const drawer = page.getByRole("dialog", { name: "Catalog" });
  // It never opens by itself.
  await expect(button).toBeVisible();
  await expect(drawer).toHaveCount(0);
  await expect(page.getByRole("tree")).toHaveCount(0);

  await button.click();
  await expect(drawer.getByRole("tree")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(drawer).toHaveCount(0);
  await expect(button).toBeFocused();

  await typeSql(page, "SELECT * FROM ");
  await button.click();
  const row = (name: string) => drawer.locator(".k-tree-item").filter({ has: page.getByText(name, { exact: true }) });
  await row("main").click();
  await drawer.getByRole("button", { name: "Insert main" }).click();
  await expect(drawer).toHaveCount(0);
  const editor = page.getByRole("textbox", { name: "SQL statement" });
  await expect(editor).toContainText("SELECT * FROM main");
  await expect(editor).toBeFocused();

  // A window made wide again shows the side in its place.
  await button.click();
  await expect(drawer).toBeVisible();
  await page.setViewportSize({ width: 1440, height: 900 });
  await expect(drawer).toHaveCount(0);
  await expect(page.getByRole("complementary", { name: "Catalog" })).toBeVisible();
});

test("Share the query says what the other person gets, then copies the text", async ({ page }) => {
  test.setTimeout(90_000);
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  await open(page);
  await typeSql(page, "SELECT 42 AS answer");
  await page.getByRole("button", { name: "More actions: New query" }).click();
  // A new query has no file a job could take.
  await expect(page.getByRole("menuitem", { name: "Schedule" })).toHaveCount(0);
  await page.getByRole("menuitem", { name: "Share the query" }).click();
  const dialog = page.getByRole("dialog", { name: "Share the query" });
  await expect(dialog).toContainText("not your result. They run it with their own access");
  await expect(dialog.getByRole("textbox", { name: "The query they get" })).toHaveValue("SELECT 42 AS answer");
  await fitsEverywhere(page, dialog, { modal: true });
  await dialog.getByRole("button", { name: "Copy the query" }).click();
  await expect(dialog.getByRole("status")).toHaveText("Copied. Paste it in a message.");
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe("SELECT 42 AS answer");
});

test("a browser that refuses to copy says so and leaves the text to copy by hand", async ({ page }) => {
  await page.addInitScript(() =>
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText: () => Promise.reject(new Error("refused")) },
    }),
  );
  await open(page);
  await page.getByRole("button", { name: "More actions: New query" }).click();
  await page.getByRole("menuitem", { name: "Share the query" }).click();
  const dialog = page.getByRole("dialog", { name: "Share the query" });
  await dialog.getByRole("button", { name: "Copy the query" }).click();
  await expect(dialog.getByRole("status")).toHaveText("Copying did not work. Select the text above and copy it.");
  await expect(dialog.getByRole("textbox", { name: "The query they get" })).toBeVisible();
});

test("the tree names kinds in words, explains a masked column, and Insert puts a name in the query", async ({
  page,
}) => {
  test.setTimeout(90_000);
  await open(
    page,
    {},
    {
      [`GET ${WS}/schemas/sch_sales/objects`]: {
        json: {
          items: [
            { ...OBJECT_ORDER, columns: undefined },
            { ...OBJECT_ORDER, id: "mv_daily", name: "daily", kind: "materialized_view", columns: undefined },
          ],
        },
      },
      [`GET ${WS}/objects/tbl_order`]: {
        json: { ...OBJECT_ORDER, columns: OBJECT_ORDER.columns.map((c) => ({ ...c, masked: c.name === "amount" })) },
      },
      [`GET ${WS}/schemas/sch_ops/objects`]: { json: { items: [] } },
    },
  );
  const tree = page.getByRole("tree");
  const row = (name: string) => tree.locator(".k-tree-item").filter({ has: page.getByText(name, { exact: true }) });
  await row("main").click();
  await row("ops").click();
  await expect(tree.getByText("Empty, or nothing you can see.")).toBeVisible();
  await row("ops").click();
  await row("sales").click();
  await expect(row("daily")).toContainText("materialized view");
  await expect(tree.getByText("materialized_view")).toHaveCount(0);
  await row("order").click();
  await expect(row("amount").getByText("masked", { exact: true })).toHaveAttribute(
    "title",
    "You see this column masked.",
  );
  // The chosen row has the button; the others do not.
  await row("daily").click();
  const insert = tree.getByRole("button", { name: "Insert daily" });
  await expect(tree.getByRole("button", { name: /^Insert / })).toHaveCount(1);
  await fitsEverywhere(page, row("daily"), { from: 1024 });
  await page.setViewportSize({ width: 1440, height: 900 });
  const editor = page.getByRole("textbox", { name: "SQL statement" });
  await typeSql(page, "SELECT * FROM ");
  await insert.click();
  await expect(editor).toHaveText("SELECT * FROM main.sales.daily");
  // A double click on the button is two presses of it, not a third insert from the row below it.
  await typeSql(page, "x ");
  await insert.dblclick();
  await expect(editor).toHaveText("x main.sales.dailymain.sales.daily");
});

test("an engine error names its class, SQLSTATE and line, and marks the line", async ({ page }) => {
  await open(page, {
    state: () =>
      statement("failed", {
        error: {
          code: "KRISHIV_STATEMENT_FAILED",
          class: "UNRESOLVED_COLUMN.WITH_SUGGESTION",
          sqlstate: "42703",
          message: "A column with name `rgn` cannot be resolved.",
          support_id: "sup-42",
          // Line 2, column 8 of the text below, as 0-based UTF-8 bytes (`stop` included).
          position: { start: 14, stop: 16 },
        },
      }),
  });
  await typeSql(page, "SELECT\n  device_rgn\nFROM samples.fleet.devices");
  await page.keyboard.press("ControlOrMeta+Enter");
  const alert = page.getByRole("alert");
  await expect(alert.getByRole("heading")).toHaveText("The statement failed");
  await expect(alert).toContainText("A column with name `rgn` cannot be resolved.");
  await expect(alert).toContainText("UNRESOLVED_COLUMN.WITH_SUGGESTION");
  await expect(alert).toContainText("42703");
  await expect(alert).toContainText("sup-42");
  await expect(alert).toContainText("Correct the statement: check the spelling");
  await expect(page.getByText("Line 2, column 8")).toBeVisible();
  await expect(page.locator(".cm-line.cm-k-error")).toHaveText("  device_rgn");
  await page.getByRole("button", { name: "Go to line 2" }).click();
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toBeFocused();
  // The text stays as it was; the next edit clears the mark.
  await page.keyboard.type("x");
  await expect(page.locator(".cm-k-error")).toHaveCount(0);
});

test("the server's own hint replaces the class hint, and a class without advice shows none", async ({ page }) => {
  const script: Script = {
    state: () =>
      statement("failed", {
        error: {
          code: "KRISHIV_STATEMENT_FAILED",
          class: "UNRESOLVED_COLUMN.WITH_SUGGESTION",
          message: "A column with name `rgn` cannot be resolved.",
          hint: "Did you mean region?",
        },
      }),
  };
  await open(page, script);
  await typeSql(page, "SELECT rgn");
  await page.keyboard.press("ControlOrMeta+Enter");
  const alert = page.getByRole("alert");
  await expect(alert).toContainText("Did you mean region?");
  await expect(alert).not.toContainText("Correct the statement");
  script.state = () =>
    statement("failed", {
      error: { code: "KRISHIV_STATEMENT_FAILED", class: "SOMETHING_NEW", message: "Something else went wrong." },
    });
  await page.keyboard.press("ControlOrMeta+Enter");
  await expect(alert).toContainText("Something else went wrong.");
  await expect(alert.locator("p.muted")).toHaveCount(0);
});

const FAILED_AT_2_8 = () =>
  statement("failed", {
    error: {
      code: "KRISHIV_STATEMENT_FAILED",
      class: "UNRESOLVED_COLUMN.WITH_SUGGESTION",
      sqlstate: "42703",
      message: "A column with name `rgn` cannot be resolved.",
      position: { start: 14, stop: 16 },
    },
  });

test("a run that fails after the text was edited says where, but marks nothing in the changed text", async ({
  page,
}) => {
  const script: Script = { state: () => statement("running") };
  await open(page, script);
  await typeSql(page, "SELECT\n  device_rgn\nFROM samples.fleet.devices");
  await page.keyboard.press("ControlOrMeta+Enter");
  await expect(page.getByRole("button", { name: "Cancel" })).toBeEnabled();
  // A line above the failing one: line 2 of the text that ran is line 3 now.
  await page.keyboard.press("ControlOrMeta+Home");
  await page.keyboard.insertText("-- note\n");
  script.state = FAILED_AT_2_8;
  await expect(page.getByText("Line 2, column 8")).toBeVisible({ timeout: 10_000 });
  await expect(page.locator(".cm-k-error")).toHaveCount(0);
  await expect(page.getByRole("button", { name: /^Go to line/ })).toHaveCount(0);
});

test("an edit after a failed run takes Go to line away; the details stay", async ({ page }) => {
  await open(page, { state: FAILED_AT_2_8 });
  await typeSql(page, "SELECT\n  device_rgn\nFROM samples.fleet.devices");
  await page.keyboard.press("ControlOrMeta+Enter");
  const go = page.getByRole("button", { name: "Go to line 2" });
  await expect(go).toBeVisible();
  await page.getByRole("textbox", { name: "SQL statement" }).click();
  await page.keyboard.press("ControlOrMeta+Home");
  await page.keyboard.insertText("-- note\n");
  await expect(go).toHaveCount(0);
  await expect(page.getByText("Line 2, column 8")).toBeVisible();
});

const COMPUTES_ROUTE = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes";
const START_ROUTE = "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/default:start";
const crashed = (privileges: string[]) => ({
  json: {
    items: COMPUTES.items
      .filter((c) => c.name === "default")
      .map((c) => ({ ...c, state: "failed", start_refusal: "crash_loop", privileges })),
  },
});
/** The first run is refused; a repeat with the same key answers the stored statement, which failed. */
const STOPPED_REFUSAL = {
  status: 409,
  json: {
    error: {
      code: "not_ready",
      class: "KRISHIV_COMPUTE_STOPPED",
      message: "KRISHIV_COMPUTE_STOPPED: crash_loop",
      support_id: "req_1",
    },
  },
};
const STOPPED_FAILURE = () =>
  statement("failed", {
    error: { class: "KRISHIV_COMPUTE_STOPPED", message: "The statement did not run: crash_loop" },
  });

test("a query on a compute that crashed repeatedly says so; Start starts it and runs the query again", async ({
  page,
}) => {
  const script: Script = { refuse: STOPPED_REFUSAL };
  const calls = await open(page, script, {
    [COMPUTES_ROUTE]: crashed(["USE", "RUN"]),
    [START_ROUTE]: { status: 202, json: { id: "op-1", state: "running" } },
  });
  await typeSql(page, "SELECT 1");
  await page.getByRole("button", { name: "Run", exact: true }).click();
  const alert = page.getByRole("alert");
  await expect(alert.getByRole("heading")).toHaveText("The query did not run: default is stopped");
  await expect(alert).toContainText("It failed several times in a row.");
  delete script.refuse;
  // The query that did not run is sent again, not what the editor holds now.
  await typeSql(page, "SELECT 2");
  const started = page.waitForRequest((r) => r.method() === "POST" && r.url().endsWith("/computes/default:start"));
  await alert.getByRole("button", { name: "Start default and run again" }).click();
  await started;
  await expect(page.getByRole("region", { name: "Result rows" })).toBeVisible();
  const posts = calls.filter((c) => c.method === "POST");
  expect(posts.map((c) => c.body?.text)).toEqual(["SELECT 1", "SELECT 1"]);
});

test("a start that fails from the SQL page says why and sends no query", async ({ page }) => {
  const calls = await open(
    page,
    { run: STOPPED_FAILURE, state: STOPPED_FAILURE },
    {
      [COMPUTES_ROUTE]: crashed(["USE", "RUN"]),
      [START_ROUTE]: {
        status: 409,
        json: { error: { code: "not_ready", message: "The install's budget is used.", support_id: "req_1" } },
      },
    },
  );
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await page.getByRole("button", { name: "Start default and run again" }).click();
  await expect(page.getByText("default did not start. The install's budget is used.")).toBeVisible();
  expect(calls.filter((c) => c.method === "POST")).toHaveLength(1);
});

test("without the right to start, a stopped compute's refusal has no Start", async ({ page }) => {
  await open(page, { refuse: STOPPED_REFUSAL }, { [COMPUTES_ROUTE]: crashed(["USE"]) });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("KRISHIV_COMPUTE_STOPPED");
  await expect(page.getByRole("button", { name: /^Start default/ })).toHaveCount(0);
});

test("an expired result says so and runs again", async ({ page }) => {
  const calls = await open(page, {
    result: () => ({
      status: 410,
      json: { error: { code: "KRISHIV_STATEMENT_EXPIRED", message: "expired", support_id: "sup-410" } },
    }),
  });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByRole("heading", { name: "This result has expired" })).toBeVisible();
  // Run again sends the statement that expired, not what the editor holds now.
  await typeSql(page, "SELECT 'something else'");
  await page.getByRole("button", { name: "Run again" }).click();
  await expect.poll(() => calls.filter((c) => c.method === "POST").length).toBe(2);
  const posts = calls.filter((c) => c.method === "POST");
  expect(posts[1]?.body?.text).toBe(posts[0]?.body?.text);
  expect(posts[1]?.body?.text).not.toBe("SELECT 'something else'");
});

/** A promise the test settles: `open()` lets a held call answer. */
function gate(): { held: Promise<void>; open: () => void } {
  let open = () => {};
  const held = new Promise<void>((r) => (open = r));
  return { held, open };
}

test("Cancel while a run is being sent cancels that run once it has an id, not the last one", async ({ page }) => {
  let n = 0;
  const script: Script = {
    run: () => statement("running", { id: `st-${++n}` }),
    state: () => statement("succeeded", { row_count: 3 }),
  };
  const calls = await open(page, script);
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByText("Succeeded")).toBeVisible();
  const g = gate();
  script.holdRun = g.held;
  script.state = () => statement("running", { id: "st-2" });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  const cancel = page.getByRole("button", { name: /^Cancel/ });
  await cancel.click();
  await expect(cancel).toBeDisabled(); // "Cancelling…" until the run's id arrives and its cancel answers
  await page.waitForTimeout(300);
  expect(calls.filter((c) => c.path.endsWith(":cancel"))).toEqual([]);
  g.open();
  await expect
    .poll(() => calls.filter((c) => c.path.endsWith(":cancel")).map((c) => c.path))
    .toEqual(["/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-2:cancel"]);
});

test("a statement without rows says it is done", async ({ page }) => {
  await open(page, {
    state: () => statement("succeeded", { statement_kind: "command", elapsed_ms: 220 }),
  });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByText("Statement done in 220 ms. This statement returns no rows.")).toBeVisible();
});

const EARLY = "Reading the list of computes. The query runs as soon as it is there.";

/** Opens the editor with the computes read held, types `SELECT 1` and presses Ctrl+Enter before it answers. */
async function runEarly(page: Page, answer: { status?: number; json: unknown } = { json: COMPUTES }) {
  const g = gate();
  const now = { ...answer };
  await stubApi(page);
  const calls = await statements(page, {});
  await page.route(
    (url) => url.pathname === `${WS}/computes`,
    async (route) => {
      await g.held;
      await route.fulfill({ status: now.status ?? 200, json: now.json });
    },
  );
  await page.goto("/w/acme/sql");
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toBeVisible();
  await typeSql(page, "SELECT 1");
  await page.keyboard.press("ControlOrMeta+Enter");
  await expect(page.getByText(EARLY)).toBeVisible();
  const posts = () => calls.filter((c) => c.method === "POST").map((c) => c.body?.text);
  expect(posts()).toEqual([]);
  return { ...g, posts, now };
}

test("Ctrl+Enter before the computes are read runs that text once they are", async ({ page }) => {
  const run = await runEarly(page);
  await fitsEverywhere(page, page.locator(".sqlx-res"));
  // What is typed after the key press is not what was run.
  await typeSql(page, "SELECT 2");
  run.open();
  await expect(page.getByRole("region", { name: "Result rows" })).toBeVisible();
  expect(run.posts()).toEqual(["SELECT 1"]);
});

test("an early run can be taken back", async ({ page }) => {
  const run = await runEarly(page);
  await page.getByRole("button", { name: "Do not run it" }).click();
  await expect(page.getByText(EARLY)).toHaveCount(0);
  run.open();
  await expect(page.getByRole("button", { name: "Run", exact: true })).toBeEnabled();
  expect(run.posts()).toEqual([]);
});

test("an early run without any compute is dropped, and the panel says why", async ({ page }) => {
  const run = await runEarly(page, { json: { items: [] } });
  run.open();
  await expect(page.getByRole("heading", { name: "No compute to run on" })).toBeVisible();
  expect(run.posts()).toEqual([]);
});

test("a failed read of the computes can be tried again, and the early run follows it", async ({ page }) => {
  const error = { error: { code: "KRISHIV_FORBIDDEN", message: "The computes cannot be read." } };
  const run = await runEarly(page, { status: 403, json: error });
  run.open();
  const part = page.locator(".sqlx-res");
  const retry = part.getByRole("button", { name: "Try again" });
  await expect(retry).toBeVisible();
  expect(run.posts()).toEqual([]);
  Object.assign(run.now, { status: 200, json: COMPUTES });
  await retry.click();
  await expect(page.getByRole("region", { name: "Result rows" })).toBeVisible();
  expect(run.posts()).toEqual(["SELECT 1"]);
});

const LAST_TEXT = "SELECT region, count(*) FROM samples.fleet.devices WHERE model = ? GROUP BY region";
const lastRow = (over: Json = {}) =>
  queryRow({
    query_id: "q_last",
    state: "finished",
    statement_text: LAST_TEXT,
    submitted_at: "2026-11-28T17:20:00Z",
    statement_id: "st-1",
    ...over,
  });
const lastList = (...items: unknown[]): Overrides => ({
  [`GET ${WS}/queries`]: { json: { items, next_page_token: null } },
});

test("an editor that has run nothing offers the person's last query and its result", async ({ page }) => {
  const calls = await open(page, {}, lastList(lastRow()));
  const last = page.getByRole("region", { name: "Your last query here" });
  await expect(last).toContainText(LAST_TEXT);
  await expect(last).toContainText("Succeeded");
  await fitsEverywhere(page, page.locator(".sqlx-res"));
  await last.getByRole("button", { name: "Show its result" }).click();
  await expect(page.getByRole("region", { name: "Result rows" }).getByRole("row")).toHaveCount(4);
  await expect(last).toHaveCount(0);
  expect(calls.filter((c) => c.method === "POST")).toEqual([]);
});

test("a last query whose result is gone says so and still offers its text", async ({ page }) => {
  await open(page, {}, lastList(lastRow()));
  await page.route(
    (url) => url.pathname === `${WS}/statements/st-1`,
    (route) => route.fulfill({ status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } } }),
  );
  const last = page.getByRole("region", { name: "Your last query here" });
  await last.getByRole("button", { name: "Show its result" }).click();
  await expect(last.getByRole("alert")).toHaveText("Its result is no longer kept. Open its text to run it again.");
  await expect(last.getByRole("button", { name: "Show its result" })).toHaveCount(0);
  await expect(last.getByRole("button", { name: "Open its text" })).toBeEnabled();
});

test("a newer last query does not keep what the one before it answered", async ({ page }) => {
  const live = lastRow({ phase: "live", source: "other", state: "running" });
  await open(page, {}, lastList(live));
  await page.route(
    (url) => url.pathname === `${WS}/statements/st-1`,
    (route) => route.fulfill({ status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } } }),
  );
  const last = page.getByRole("region", { name: "Your last query here" });
  await last.getByRole("button", { name: "Show its result" }).click();
  await expect(last.getByRole("alert")).toBeVisible();
  // A live query is read again while it runs, so the next read brings the newer one.
  const newer = lastRow({ query_id: "q_newer", statement_id: "st-2", statement_text: "SELECT 2" });
  await page.route(
    (url) => url.pathname === `${WS}/queries`,
    (route) => route.fulfill({ json: { items: [newer], next_page_token: null } }),
  );
  await expect(last).toContainText("SELECT 2", { timeout: 20_000 });
  await expect(last.getByRole("alert")).toHaveCount(0);
  await expect(last.getByRole("button", { name: "Show its result" })).toBeEnabled();
});

test("an expired result of the last query offers its text, never a run of the masked text", async ({ page }) => {
  const calls = await open(
    page,
    {
      result: () => ({
        status: 410,
        json: { error: { code: "KRISHIV_STATEMENT_EXPIRED", message: "expired", support_id: "sup-410" } },
      }),
    },
    {
      ...lastList(lastRow()),
      [`GET ${WS}/queries/q_last`]: { status: 503, json: { error: { code: "KRISHIV_UNAVAILABLE", message: "no" } } },
    },
  );
  await page.getByRole("button", { name: "Show its result" }).click();
  await expect(page.getByRole("heading", { name: "This result has expired" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Run again" })).toHaveCount(0);
  await page.getByRole("button", { name: "Open its text" }).click();
  await expect(page.locator(".sqlx-res").getByRole("alert")).toBeVisible();
  await expect(page.getByRole("button", { name: "Open its text" })).toBeVisible();
  expect(calls.filter((c) => c.method === "POST")).toEqual([]);
});

test("the last query's text opens in the editor as its record keeps it, and does not run", async ({ page }) => {
  const calls = await open(page, {}, { ...lastList(lastRow()), [`GET ${WS}/queries/q_last`]: { json: lastRow() } });
  const last = page.getByRole("region", { name: "Your last query here" });
  await last.getByRole("button", { name: "Open its text" }).click();
  await expect(page.getByRole("textbox", { name: /SQL/ })).toContainText(LAST_TEXT);
  expect(calls.filter((c) => c.method === "POST")).toEqual([]);
});

test("Show more is a row of the catalog tree: the arrow keys reach it and Enter reads the next page", async ({
  page,
}) => {
  const schema = (name: string) => ({ ...(SCHEMAS.cat_main as { items: Json[] }).items[0], id: `sch_${name}`, name });
  await open(page);
  await page.route(
    (url) => url.pathname === `${WS}/catalogs/cat_main/schemas`,
    (route) =>
      route.fulfill({
        json: new URL(route.request().url()).searchParams.get("page_token")
          ? { items: [schema("west")] }
          : { items: [schema("east")], next_page_token: "p2" },
      }),
  );
  const tree = page.getByRole("tree");
  const main = tree.getByRole("treeitem", { name: /^main/ }).first();
  await main.focus();
  await page.keyboard.press("ArrowRight");
  const more = tree.getByRole("treeitem", { name: "Show more" });
  await expect(more).toHaveAttribute("aria-level", "2");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("ArrowDown");
  await expect(more).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(tree.getByRole("treeitem", { name: /^west/ })).toBeVisible();
  await expect(more).toHaveCount(0);
  // The row above takes the focus and the one Tab stop of the row that is gone.
  await expect(tree.getByRole("treeitem", { name: /^east/ })).toBeFocused();
  await expect(tree.locator('[role="treeitem"][tabindex="0"]')).toHaveCount(1);
});

test("the focus stays in the catalog tree when Try again reads the page that failed", async ({ page }) => {
  const schema = (name: string) => ({ ...(SCHEMAS.cat_main as { items: Json[] }).items[0], id: `sch_${name}`, name });
  let refuse = true;
  await open(page);
  await page.route(
    (url) => url.pathname === `${WS}/catalogs/cat_main/schemas`,
    (route) => {
      if (!new URL(route.request().url()).searchParams.get("page_token"))
        return route.fulfill({ json: { items: [schema("east")], next_page_token: "p2" } });
      if (refuse) return route.fulfill({ status: 403, json: { error: { code: "KRISHIV_FORBIDDEN", message: "no" } } });
      return route.fulfill({ json: { items: [schema("west")] } });
    },
  );
  const tree = page.getByRole("tree");
  await tree.getByRole("treeitem", { name: /^main/ }).first().focus();
  await page.keyboard.press("ArrowRight");
  await tree.getByRole("button", { name: "Show more" }).click();
  const retry = tree.getByRole("treeitem", { name: /Try again/ });
  await expect(retry).toBeFocused();
  refuse = false;
  await page.keyboard.press("Enter");
  await expect(tree.getByRole("treeitem", { name: /^west/ })).toBeVisible();
  await expect(tree.getByRole("treeitem", { name: /^east/ })).toBeFocused();
});

test("without a last query, or when the history cannot be read, the empty panel stays as it is", async ({ page }) => {
  await open(page, {}, lastList());
  await expect(page.locator(".sqlx-res h2, .sqlx-res h3").first()).toBeVisible();
  await expect(page.locator(".sqlx-last")).toHaveCount(0);
  await page.route(
    (url) => url.pathname === `${WS}/queries`,
    (route) => route.fulfill({ status: 503, json: { error: { code: "KRISHIV_UNAVAILABLE", message: "no" } } }),
  );
  const answered = page.waitForResponse((r) => new URL(r.url()).pathname === `${WS}/queries`);
  await page.reload();
  await answered;
  await expect(page.locator(".sqlx-res h2, .sqlx-res h3").first()).toBeVisible();
  await expect(page.locator(".sqlx-res").getByRole("alert")).toHaveCount(0);
  await expect(page.locator(".sqlx-last")).toHaveCount(0);
});

test("without a compute the editor is read-only and there is no Run", async ({ page }) => {
  await open(page, {}, { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes": { json: { items: [] } } });
  await expect(page.getByRole("heading", { name: "No compute to run on" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Run", exact: true })).toHaveCount(0);
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toHaveAttribute("aria-readonly", "true");
});

test("the grid holds a few rows in the page and reads the next page near the end", async ({ page }) => {
  const many = (from: number, n: number) => Array.from({ length: n }, (_, i) => [`dev-${from + i}`, "eu-west", `${i}`]);
  const calls = await open(page, {
    state: () => statement("succeeded", { row_count: 15_000, elapsed_ms: 900 }),
    result: (token) =>
      token === null
        ? { json: { columns: COLUMNS, rows: many(0, 10_000), next_page_token: "p2" } }
        : { json: { columns: COLUMNS, rows: many(10_000, 5_000) } },
  });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  const grid = page.getByRole("region", { name: "Result rows" });
  // The statement's count while more pages are to read, not the rows loaded so far.
  await expect(grid.getByRole("table")).toHaveAttribute("aria-rowcount", "15001");
  expect(await grid.locator("tbody tr:not(.pad)").count()).toBeLessThan(80);
  await grid.evaluate((el) => (el.scrollTop = el.scrollHeight));
  await expect(grid.getByRole("table")).toHaveAttribute("aria-rowcount", "15001");
  // The next page's read starts after the scroll: wait for it rather than look once.
  await expect
    .poll(() => calls.filter((c) => c.path.includes("/result")).map((c) => c.path))
    .toEqual([
      "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-1/result",
      "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-1/result?page_token=p2",
    ]);
  await grid.evaluate((el) => (el.scrollTop = el.scrollHeight));
  await expect(grid.getByRole("row").last()).toContainText("dev-14999");
});

test("the toolbar's picker and the frame's agree on the compute", async ({ page }) => {
  const calls = await open(page);
  const bar = page.getByRole("toolbar", { name: "Query actions" });
  await bar.getByRole("button", { name: /default/ }).click();
  await page.getByRole("menuitemradio", { name: /etl-m/ }).click();
  await expect(page.getByRole("banner").getByRole("button", { name: /etl-m/ })).toBeVisible();
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect.poll(() => calls.find((c) => c.method === "POST")?.body?.compute).toBe("etl-m");
  expect(COMPUTES.items.some((c) => c.name === "etl-m")).toBe(true);
});

test("a failed next page is read again only on Try again", async ({ page }) => {
  const rows = Array.from({ length: 10_000 }, (_, i) => [`dev-${i}`, "eu-west", `${i}`]);
  let failNext = true;
  const calls = await open(page, {
    state: () => statement("succeeded", { elapsed_ms: 900 }),
    result: (token) =>
      token === null
        ? { json: { columns: COLUMNS, rows, next_page_token: "p2" } }
        : failNext
          ? { status: 503, json: { error: { code: "unavailable", message: "busy", support_id: "sup-503" } } }
          : { json: { columns: COLUMNS, rows: [["dev-last", "eu-west", "1"]] } },
  });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  const grid = page.getByRole("region", { name: "Result rows" });
  // More pages and no count from the statement: the count is unknown (-1).
  await expect(grid.getByRole("table")).toHaveAttribute("aria-rowcount", "-1");
  await grid.evaluate((el) => (el.scrollTop = el.scrollHeight));
  await expect(page.getByText("The next rows could not be read.")).toBeVisible();
  await grid.evaluate((el) => (el.scrollTop = el.scrollHeight - 2000));
  await grid.evaluate((el) => (el.scrollTop = el.scrollHeight));
  await page.waitForTimeout(300);
  const nextReads = () => calls.filter((c) => c.path.includes("page_token=p2")).length;
  expect(nextReads()).toBe(1);
  failNext = false;
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(grid.getByRole("table")).toHaveAttribute("aria-rowcount", "10002");
  expect(nextReads()).toBe(2);
});

test("typing over a selection of several lines breaks no policy and keeps the text right", async ({ page }) => {
  const violations: string[] = [];
  page.on("console", (m) => {
    if (m.text().includes("Content Security Policy")) violations.push(m.text());
  });
  await open(page);
  await typeSql(page, "SELECT 1\nFROM t\nWHERE x");
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.type("y");
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toHaveText("y");
  await page.keyboard.press("Enter");
  await page.keyboard.type("b");
  await page.keyboard.press("Shift+ArrowUp");
  await page.keyboard.type("z");
  // Shift+Up from the end of "b" selects from the end of "y": the line break and "b" give way to "z".
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toHaveText("yz");
  expect(violations).toEqual([]);
});

test("a finished run shows its cost", async ({ page }) => {
  await open(page, { state: () => statement("succeeded", { row_count: 3, elapsed_ms: 1400, credits: 0.0234 }) });
  await typeSql(page, "SELECT 1");
  await page.keyboard.press("ControlOrMeta+Enter");
  await expect(page.getByText("3 rows in 1.4 s. 0.023 credits.")).toBeVisible();
});

test("a result truncated at the console's hold says so, and offers no download", async ({ page }) => {
  const many = (from: number, n: number) => Array.from({ length: n }, (_, i) => [`dev-${from + i}`, "eu-west", `${i}`]);
  let read = 0;
  await open(page, {
    state: () => statement("succeeded", { row_count: 250_000, elapsed_ms: 900 }),
    result: () => {
      read += 1;
      return { json: { columns: COLUMNS, rows: many(read * 10_000, 10_000), next_page_token: `p${read + 1}` } };
    },
  });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  const grid = page.getByRole("region", { name: "Result rows" });
  await expect(grid.getByRole("table")).toBeVisible();
  // Each scroll to the end reads one more page, until the hold (10 pages) stops the reading.
  await expect(async () => {
    await grid.evaluate((el) => (el.scrollTop = el.scrollHeight));
    await expect(page.getByText(/Showing the first 100,000 rows/)).toBeVisible({ timeout: 250 });
  }).toPass();
  // No route answers a download yet, so nothing on the page offers one.
  await expect(page.locator(".sqlx-res").getByText("Download")).toHaveCount(0);
});

test("the Plan tab reads the query record when it opens; Messages lists the steps; arrows move between tabs", async ({
  page,
}) => {
  const queryReads: string[] = [];
  await open(page, {
    state: () =>
      statement("succeeded", {
        row_count: 3,
        elapsed_ms: 1400,
        started_at: NOW,
        finished_at: NOW,
        query_id: "q-77",
      }),
  });
  // The served record (`QueryRecord`): the outcome, no plan (the engine's GetQuery is not served yet).
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q-77", (route) => {
    queryReads.push(route.request().url());
    return route.fulfill({
      json: {
        id: "cmp-2/s-1/q-77",
        phase: "history",
        query_id: "q-77",
        compute_id: "cmp-2",
        session_id: "s-1",
        member_id: "mem-1",
        state: "finished",
        source: "sql_editor",
      },
    });
  });
  await typeSql(page, "SELECT region, count(*) FROM samples.fleet.devices GROUP BY region");
  await page.keyboard.press("ControlOrMeta+Enter");

  const tabs = page.getByRole("tablist", { name: "Result" });
  const results = tabs.getByRole("tab", { name: "Results" });
  await expect(results).toHaveAttribute("aria-selected", "true");
  await expect(page.getByRole("region", { name: "Result rows" }).getByRole("row")).toHaveCount(4);
  expect(queryReads).toHaveLength(0); // nobody opened the plan yet

  await results.focus();
  await page.keyboard.press("ArrowRight");
  await expect(tabs.getByRole("tab", { name: "Chart" })).toBeFocused();
  expect(queryReads).toHaveLength(0);
  await page.keyboard.press("ArrowRight");
  await expect(tabs.getByRole("tab", { name: "Plan" })).toBeFocused();
  await expect(page.getByRole("tabpanel", { name: "Plan" })).toBeVisible();
  await expect(page.getByRole("tabpanel", { name: "Plan" })).toContainText("Query plans are not shown here yet.");
  expect(queryReads).toHaveLength(1);

  await page.keyboard.press("End");
  await expect(tabs.getByRole("tab", { name: "Messages" })).toBeFocused();
  const messages = page.getByRole("tabpanel", { name: "Messages" });
  await expect(messages).toContainText("Sent to default.");
  await expect(messages).toContainText("Started running.");
  await expect(messages).toContainText("Finished in 1.4 s.");
  await expect(messages).toContainText("3 rows.");

  await page.keyboard.press("ArrowRight");
  await expect(results).toBeFocused();
  await expect(page.getByRole("region", { name: "Result rows" })).toBeVisible();
});

test("the Chart tab draws the rows read, keeps the columns chosen and fits every screen", async ({ page }) => {
  test.setTimeout(90_000);
  const columns = [
    { name: "region", type: "string" },
    { name: "devices", type: "bigint" },
    { name: "late", type: "bigint" },
  ];
  const rows = [
    ["eu-west", "312", "4"],
    ["us-east", "120", "9"],
  ];
  await open(page, { result: () => ({ json: { columns, rows } }) });
  await typeSql(page, "SELECT region, count(*) FROM samples.fleet.devices GROUP BY region");
  await page.keyboard.press("ControlOrMeta+Enter");
  await page.getByRole("tab", { name: "Chart" }).click();
  const panel = page.getByRole("tabpanel", { name: "Chart" });
  await expect(panel.getByRole("group", { name: /devices by region/ })).toBeVisible();
  await expect(panel).toContainText("312");
  await panel.getByRole("combobox", { name: "Up" }).selectOption("late");
  await expect(panel.getByRole("group", { name: /late by region/ })).toBeVisible();
  await page.getByRole("tab", { name: "Results" }).click();
  await page.getByRole("tab", { name: "Chart" }).click();
  await expect(panel.getByRole("combobox", { name: "Up" })).toHaveValue("late");
  await fitsEverywhere(page, panel);
});

test("a result without a number column says what a chart needs", async ({ page }) => {
  await open(page, { result: () => ({ json: { columns: COLUMNS.slice(0, 2), rows: [["dev-1", "eu-west"]] } }) });
  await typeSql(page, "SELECT device_id, region FROM samples.fleet.devices");
  await page.keyboard.press("ControlOrMeta+Enter");
  await page.getByRole("tab", { name: "Chart" }).click();
  await expect(page.getByRole("tabpanel", { name: "Chart" })).toContainText(
    "A chart needs a number column and one more column.",
  );
});

test("the Query page opens from the record the Plan tab read, as one cached shape", async ({ page }) => {
  const text = "SELECT region, count(*) FROM samples.fleet.devices GROUP BY region";
  const record = {
    id: "cmp-2/s-1/q-77",
    phase: "history",
    query_id: "q-77",
    compute_id: "cmp-2",
    session_id: "s-1",
    member_id: "mem-1",
    state: "finished",
    source: "sql_editor",
    statement_text: text,
    submitted_at: NOW,
    started_at: NOW,
    ended_at: NOW,
    wall_ns: 1_400_000_000,
    rows_read: 3,
    bytes_scanned: 2048,
  };
  await open(page, {
    state: () =>
      statement("succeeded", { row_count: 3, elapsed_ms: 1400, started_at: NOW, finished_at: NOW, query_id: "q-77" }),
  });
  // The Plan tab's read answers; every later read of the record waits, so the Query page has only the cache.
  let reads = 0;
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q-77", async (route) => {
    if (++reads === 1) return route.fulfill({ json: record });
    await new Promise(() => {});
  });
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries?*", (route) =>
    route.fulfill({ json: { items: [record] } }),
  );
  await typeSql(page, text);
  await page.keyboard.press("ControlOrMeta+Enter");
  await page.getByRole("tablist", { name: "Result" }).getByRole("tab", { name: "Plan" }).click();
  await expect(page.getByRole("tabpanel", { name: "Plan" })).toContainText("Query plans are not shown here yet.");

  await page
    .getByRole("navigation", { name: "Workspace" })
    .getByRole("link", { name: "Activity", exact: true })
    .click();
  const grid = page.getByRole("region", { name: "List of finished queries", exact: true });
  await grid.getByRole("link", { name: text }).click();
  await expect(page).toHaveURL(/\/w\/acme\/queries\/q-77$/);
  const fact = (label: string) =>
    page.locator(".k-facts > div", { has: page.locator("dt", { hasText: label }) }).locator("dd");
  await expect(fact("Data read")).toHaveText("2 KiB");
  await expect(fact("Rows read")).toHaveText("3");
  // Shown from the Plan tab's read alone: any later read of the record is held unanswered.
  expect(reads).toBeGreaterThanOrEqual(1);
});

test.describe("rows of a statement that still runs", () => {
  const some = (from: number, n: number) => Array.from({ length: n }, (_, i) => [`dev-${from + i}`, "eu-west", `${i}`]);
  const reads = (calls: { path: string; at: number }[]) => calls.filter((c) => c.path.includes("/result"));
  const pageError = (status: number, cls: string, message: string, code = "conflict") => ({
    status,
    json: { error: { code, class: cls, message, support_id: "sup-1" } },
  });
  const start = (page: Page) => page.getByRole("button", { name: "Run", exact: true }).click();
  const gridOf = (page: Page) => page.getByRole("region", { name: "Result rows" });

  test("show as they come; an empty page is asked again, paced, with the same token", async ({ page }) => {
    let ended = false;
    let empties = 0;
    const calls = await open(page, {
      state: () =>
        ended ? statement("succeeded", { row_count: 5, elapsed_ms: 9000 }) : statement("running", { stage: "Reading" }),
      result: (token) => {
        if (token === null) return { json: { columns: [], rows: [], next_page_token: "p1" } };
        if (token === "p1") return { json: { columns: COLUMNS, rows: some(0, 3), next_page_token: "p2" } };
        if (!ended) {
          empties++;
          return { json: { columns: COLUMNS, rows: [], next_page_token: "p2" } };
        }
        return { json: { columns: COLUMNS, rows: some(3, 2) } };
      },
    });
    await start(page);
    const grid = gridOf(page);
    await expect(grid.getByRole("row")).toHaveCount(4);
    await expect(grid.getByRole("table")).toHaveAttribute("aria-rowcount", "-1");
    await expect(page.getByText("These are the rows so far. More are read as you scroll.")).toBeVisible();
    await expect(page.getByRole("button", { name: "Cancel", exact: true })).toBeVisible();
    await expect.poll(() => empties).toBeGreaterThanOrEqual(2);
    const at = reads(calls)
      .filter((c) => c.path.endsWith("page_token=p2"))
      .map((c) => c.at);
    expect((at[1] ?? 0) - (at[0] ?? 0)).toBeGreaterThan(900);

    // The grid is the same element through the end of the run: it keeps the focus.
    await grid.focus();
    ended = true;
    await expect(page.getByText("5 rows in 9 s.")).toBeVisible();
    await expect(grid.getByRole("row")).toHaveCount(6);
    await expect(grid).toBeFocused();
  });

  test("a statement that fails while it is read shows its own error", async ({ page }) => {
    let failed = false;
    await open(page, {
      state: () =>
        failed
          ? statement("failed", { error: { class: "DIVIDE_BY_ZERO", sqlstate: "22012", message: "Division by zero." } })
          : statement("running"),
      result: (token) => {
        if (token === null) return { json: { columns: COLUMNS, rows: some(0, 3), next_page_token: "p1" } };
        failed = true;
        return pageError(409, "DIVIDE_BY_ZERO", "Division by zero.");
      },
    });
    await start(page);
    await expect(page.getByText("Division by zero.")).toBeVisible();
    await expect(page.getByText("The next rows could not be read.")).toHaveCount(0);
    await expect(gridOf(page)).toHaveCount(0);
  });

  test("the rows so far and the pages that are gone fit every screen, light and dark", async ({ page }) => {
    test.setTimeout(90_000);
    let gone = false;
    // One column: a wider table scrolls inside its own box, which the check would call off-screen.
    const columns = COLUMNS.slice(0, 1);
    const rows = some(0, 3).map((r) => r.slice(0, 1));
    await open(page, {
      state: () => statement("running", { stage: "Reading" }),
      result: (token) => {
        if (gone) return pageError(409, "KRISHIV_STATEMENT_PAGE_GONE", "gone");
        return token === null
          ? { json: { columns, rows, next_page_token: "p1" } }
          : { json: { columns, rows: [], next_page_token: "p1" } };
      },
    });
    await start(page);
    const part = page.locator(".sqlx-res");
    await expect(page.getByText("These are the rows so far. More are read as you scroll.")).toBeVisible();
    await fitsEverywhere(page, part);
    gone = true;
    await expect(page.getByRole("alert")).toContainText("The compute no longer holds the next rows.");
    await fitsEverywhere(page, part);
  });

  test("rows the compute no longer holds: the rows read stay, with Run again once it ended", async ({ page }) => {
    let ended = false;
    const calls = await open(page, {
      state: () => (ended ? statement("succeeded", { row_count: 9, elapsed_ms: 900 }) : statement("running")),
      result: (token) =>
        token === null
          ? { json: { columns: COLUMNS, rows: some(0, 3), next_page_token: "p1" } }
          : pageError(409, "KRISHIV_STATEMENT_PAGE_GONE", "gone"),
    });
    await start(page);
    await expect(page.getByRole("alert")).toContainText("The compute no longer holds the next rows.");
    await expect(gridOf(page).getByRole("row")).toHaveCount(4);
    const again = page.getByRole("button", { name: "Run again" });
    await expect(again).toBeDisabled();
    ended = true;
    await again.click();
    await expect.poll(() => calls.filter((c) => c.method === "POST").length).toBe(2);
  });

  test("a type the console cannot show: the server's sentence, and no retry", async ({ page }) => {
    const calls = await open(page, {
      state: () => statement("running"),
      result: () => pageError(422, "KRISHIV_STATEMENT_TYPE_NOT_SHOWN", "Cast column v to string.", "invalid"),
    });
    await start(page);
    await expect(page.getByText("Cast column v to string.")).toBeVisible();
    await expect(page.getByRole("button", { name: "Try again" })).toHaveCount(0);
    await page.waitForTimeout(1500);
    expect(reads(calls)).toHaveLength(1);
  });

  test("a cancelled statement keeps the rows already read", async ({ page }) => {
    let cancelled = false;
    const calls = await open(page, {
      state: () => statement(cancelled ? "cancelled" : "running"),
      cancel: () => {
        cancelled = true;
        return statement("cancelled");
      },
      result: (token) => ({
        json: { columns: COLUMNS, rows: token === null ? some(0, 3) : [], next_page_token: "p1" },
      }),
    });
    await start(page);
    await expect(gridOf(page).getByRole("row")).toHaveCount(4);
    await page.getByRole("button", { name: "Cancel", exact: true }).click();
    await expect(page.getByText("The statement was cancelled before it finished.")).toBeVisible();
    await expect(gridOf(page).getByRole("row")).toHaveCount(4);
    await expect(gridOf(page).getByRole("table")).toHaveAttribute("aria-rowcount", "4");
    const before = reads(calls).length;
    await page.waitForTimeout(1500);
    expect(reads(calls).length - before).toBeLessThanOrEqual(1);
  });
});
