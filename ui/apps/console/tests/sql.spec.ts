// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// SQL editor (UI1-5a): a query to rows; the selection runs alone; cancel reaches the API within 1 s of the click; an
// engine error names its class, SQLSTATE and line, and marks the line; an expired result offers Run again; a person
// without a compute cannot run; the grid reads the next page near the end; UI1-5b: a read past the threshold asks
// once (UI8), a finished run shows its cost, the whole result downloads as CSV or Parquet from the rows path
// (audited there), and a truncated result offers "download all".
import { expect, test, type Page, type Route } from "@playwright/test";
import { CATALOGS, COMPUTES, NOW, stubApi, type Overrides } from "./stubs";

type Json = Record<string, unknown>;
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
  state?: () => Json;
  cancel?: () => Json;
  result?: (token: string | null) => { status?: number; json: Json };
  /** The estimate's answer (UI8); by default a small read that never asks. Its request bodies land in `estimates`. */
  estimate?: () => Json;
  estimates?: Json[];
  /** The estimate answers only once this settles (a hung call, or one that answers after Cancel). */
  holdEstimate?: Promise<void>;
  /** The run's POST answers only once this settles (a submission still on its way). */
  holdRun?: Promise<void>;
  /** The completion's answer for a request `{text, cursor, compute}`; by default nothing to offer and no error. */
  complete?: (req: { text: string; cursor: number; compute?: string }) => Json;
};

async function statements(page: Page, script: Script) {
  const calls: { method: string; path: string; body?: Json; headers: Record<string, string>; at: number }[] = [];
  await page.route(
    (url) => url.pathname === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements:estimate",
    async (route: Route) => {
      script.estimates?.push(JSON.parse(route.request().postData() ?? "{}") as Json);
      if (script.holdEstimate) await script.holdEstimate;
      return route.fulfill({ json: script.estimate?.() ?? { estimate: { bytes: 1000, files: 1 } } });
    },
  );
  await page.route(
    (url) => url.pathname === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements:complete",
    async (route: Route) => {
      const req = JSON.parse(route.request().postData() ?? "{}") as { text: string; cursor: number; compute?: string };
      return route.fulfill({ json: script.complete?.(req) ?? { from: req.cursor, items: [], parse_error: null } });
    },
  );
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
        return route.fulfill({ json: script.run?.() ?? statement("running") });
      }
      if (req.method() === "POST" && verb === ":cancel")
        return route.fulfill({ json: script.cancel?.() ?? statement("cancelled") });
      if (verb === "/result" && url.searchParams.has("download"))
        return route.fulfill({
          contentType: url.searchParams.get("download") === "csv" ? "text/csv" : "application/vnd.apache.parquet",
          headers: { "Content-Disposition": 'attachment; filename="st-1"' },
          body: "device_id,region,late_readings\ndev-04417,eu-west,312\n",
        });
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
  await expect(page.getByText("Line 2, column 8")).toBeVisible();
  await expect(page.locator(".cm-line.cm-k-error")).toHaveText("  device_rgn");
  await page.getByRole("button", { name: "Go to line 2" }).click();
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toBeFocused();
  // The text stays as it was; the next edit clears the mark.
  await page.keyboard.type("x");
  await expect(page.locator(".cm-k-error")).toHaveCount(0);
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

/** Lets a held estimate answer (one well under the threshold) and waits until the page has it. */
async function answerEstimate(page: Page, g: { open: () => void }) {
  const answered = page.waitForResponse((r) => r.url().endsWith("/statements:estimate"));
  g.open();
  await answered;
  await page.waitForTimeout(300);
}

test("Cancel drops an estimate that does not answer, and nothing runs when it answers later", async ({ page }) => {
  const g = gate();
  const calls = await open(page, { holdEstimate: g.held });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByText("Checking how much this reads…")).toBeVisible();
  await page.getByRole("button", { name: "Cancel" }).click();
  await expect(page.getByRole("button", { name: "Run", exact: true })).toBeEnabled();
  await expect(page.getByText("Checking how much this reads…")).toBeHidden();
  // The estimate answers after Cancel, below the threshold: its run must not go.
  await answerEstimate(page, g);
  expect(calls.filter((c) => c.method === "POST")).toEqual([]);
});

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

test("Cancel during a later run's hung estimate drops it and sends no cancel for the finished run", async ({
  page,
}) => {
  const script: Script = { state: () => statement("succeeded", { row_count: 3 }) };
  const calls = await open(page, script);
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByText("Succeeded")).toBeVisible();
  const g = gate();
  script.holdEstimate = g.held;
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByText("Checking how much this reads…")).toBeVisible();
  await page.getByRole("button", { name: "Cancel" }).click();
  await expect(page.getByText("Checking how much this reads…")).toBeHidden();
  await expect(page.getByRole("button", { name: "Run", exact: true })).toBeEnabled();
  await answerEstimate(page, g);
  expect(calls.filter((c) => c.path.endsWith(":cancel"))).toEqual([]);
  expect(calls.filter((c) => c.method === "POST")).toHaveLength(1);
});

test("a statement without rows says it is done", async ({ page }) => {
  await open(page, {
    state: () => statement("succeeded", { statement_kind: "command", elapsed_ms: 220 }),
  });
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByText("Statement done in 220 ms. This statement returns no rows.")).toBeVisible();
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

test("a statement past the read threshold shows the estimate and asks once (UI8)", async ({ page }) => {
  const estimates: Json[] = [];
  const calls = await open(page, {
    estimates,
    estimate: () => ({ estimate: { bytes: 12_345_000_000, files: 840 }, confirm_above_bytes: 10_000_000_000 }),
  });
  const runs = () =>
    calls.filter((c) => c.method === "POST" && c.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements");
  await typeSql(page, "SELECT * FROM samples.fleet.readings");
  await page.keyboard.press("ControlOrMeta+Enter");

  const ask = page.getByRole("alertdialog", { name: "This statement reads about 12.3 GB" });
  await expect(ask).toContainText("It scans 840 files, more than this workspace's 10 GB limit");
  expect(estimates[0]).toEqual({ text: "SELECT * FROM samples.fleet.readings", compute: "default" });
  expect(runs()).toHaveLength(0);

  await ask.getByRole("button", { name: "Don't run" }).click();
  await expect(ask).toBeHidden();
  await expect(page.getByText("Run a query to see its rows")).toBeVisible();
  expect(runs()).toHaveLength(0);

  await page.getByRole("button", { name: "Run", exact: true }).click();
  await ask.getByRole("button", { name: "Run anyway" }).click();
  await expect(page.getByRole("region", { name: "Result rows" }).getByRole("row")).toHaveCount(4);
  expect(runs()).toHaveLength(1);

  // The same text on the same compute is not asked about again in this tab.
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect.poll(() => runs().length).toBe(2);
  await expect(ask).toBeHidden();
  expect(estimates).toHaveLength(2);
});

test("a stopped compute gives no estimate and the run goes ahead without asking", async ({ page }) => {
  const calls = await open(page, { estimate: () => ({ estimate: null, reason: "compute_not_running" }) });
  await typeSql(page, "SELECT 1");
  await page.keyboard.press("ControlOrMeta+Enter");
  await expect(page.getByRole("region", { name: "Result rows" })).toBeVisible();
  await expect(page.getByRole("alertdialog")).toHaveCount(0);
  expect(calls.filter((c) => c.method === "POST")).toHaveLength(1);
});

test("a finished run shows its cost", async ({ page }) => {
  await open(page, { state: () => statement("succeeded", { row_count: 3, elapsed_ms: 1400, credits: 0.0234 }) });
  await typeSql(page, "SELECT 1");
  await page.keyboard.press("ControlOrMeta+Enter");
  await expect(page.getByText("3 rows in 1.4 s. 0.023 credits.")).toBeVisible();
});

test("the whole result downloads as CSV or Parquet from the rows path, named after the query", async ({ page }) => {
  const calls = await open(page);
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByText("3 rows in 1.4 s.")).toBeVisible();

  await page.getByRole("button", { name: "Download" }).click();
  const csv = page.getByRole("menuitem", { name: "CSV" });
  await expect(csv).toHaveAttribute(
    "href",
    "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-1/result?download=csv",
  );
  await expect(page.getByRole("menuitem", { name: "Parquet" })).toHaveAttribute(
    "href",
    "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-1/result?download=parquet",
  );
  const [file] = await Promise.all([page.waitForEvent("download"), csv.click()]);
  expect(file.suggestedFilename()).toBe("result.csv");
  await expect(page.getByRole("menuitem", { name: "CSV" })).toBeHidden();
  // The browser fetches a download itself (page routes do not see it); the download names its address.
  const at = new URL(file.url());
  expect(at.pathname + at.search).toBe("/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-1/result?download=csv");
  // The page's own reads stay JSON pages; the download is the browser's, not a page read into the tab.
  expect(calls.filter((c) => c.path.includes("/result") && !c.path.includes("download=")).length).toBe(1);

  await page.getByRole("button", { name: "Download" }).click();
  const [parquet] = await Promise.all([
    page.waitForEvent("download"),
    page.getByRole("menuitem", { name: "Parquet" }).click(),
  ]);
  expect(parquet.suggestedFilename()).toBe("result.parquet");
  expect(new URL(parquet.url()).search).toBe("?download=parquet");
});

test("a result truncated at the console's hold offers download all", async ({ page }) => {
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
  const all = page.getByRole("link", { name: "Download all as CSV" });
  await expect(all).toHaveAttribute(
    "href",
    "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/statements/st-1/result?download=csv",
  );
  await expect(all).toHaveAttribute("download", "result.csv");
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

  await page.getByRole("navigation").getByRole("link", { name: "Queries", exact: true }).first().click();
  const grid = page.getByRole("region", { name: "List of finished queries", exact: true });
  await grid.getByRole("link", { name: text }).click();
  await expect(page).toHaveURL(/\/w\/acme\/queries\/q-77$/);
  await expect(page.getByLabel("What the query took")).toContainText(/Data read\s*2 KiB/);
  await expect(page.getByLabel("What the query took")).toContainText(/Rows read\s*3/);
  // Shown from the Plan tab's read alone: any later read of the record is held unanswered.
  expect(reads).toBeGreaterThanOrEqual(1);
});

test("names are offered as you type and a parse error is underlined after a pause, within the policy", async ({
  page,
}) => {
  const violations: string[] = [];
  page.on("console", (m) => {
    if (m.text().includes("Content Security Policy")) violations.push(m.text());
  });
  const asked: { text: string; cursor: number; compute?: string }[] = [];
  await open(page, {
    complete: (req) => {
      asked.push(req);
      const word = /[A-Za-z_]+$/.exec(req.text.slice(0, req.cursor))?.[0] ?? "";
      const bad = req.text.indexOf("FORM");
      const line = req.text.slice(0, bad).split("\n").length;
      const column = bad - req.text.lastIndexOf("\n", bad - 1);
      return {
        from: req.cursor - word.length,
        items: [
          { label: "device_region", kind: "column", detail: "STRING" },
          { label: "device_id", kind: "column", detail: "BIGINT" },
        ].filter((i) => i.label.startsWith(word)),
        parse_error:
          bad < 0
            ? null
            : {
                error_class: "PARSE_SYNTAX_ERROR",
                message: "Syntax error at or near 'FORM'.",
                position: { line, column },
              },
      };
    },
  });
  await typeSql(page, "SELECT ");
  await page.keyboard.type("device_r");
  const list = page.getByRole("listbox");
  await expect(list.getByRole("option")).toHaveText(["device_regionSTRING"]);
  // CodeMirror ignores an accept within its `interactionDelay` (75 ms) of the list changing, so a person's Enter
  // typed with the last letter is not taken as a choice; a loaded runner can press within it (one full-suite flake).
  await page.waitForTimeout(150);
  await page.keyboard.press("Enter");
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toHaveText("SELECT device_region");
  expect(asked.at(-1)).toMatchObject({ compute: "default" });

  await page.keyboard.insertText("\nFORM t");
  const mark = page.locator(".cm-lintRange-error");
  await expect(mark).toHaveText("FORM");
  await mark.hover();
  await expect(page.locator(".cm-tooltip-lint")).toContainText("Syntax error at or near 'FORM'. [PARSE_SYNTAX_ERROR]");
  // Fixed: the mark goes after the next pause.
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.insertText("SELECT device_region\nFROM t");
  await expect(mark).toHaveCount(0);
  expect(violations).toEqual([]);
});

test("the catalog tree reads each level when it opens and inserts a quoted name at the cursor", async ({ page }) => {
  await open(page);
  const tree = page.getByRole("tree", { name: "Catalog" });
  const row = (key: string) => tree.locator(`[data-key="${key}"]`);
  const click = (key: string) => row(key).locator(".k-tree-item").first().click();
  await expect(tree.getByRole("treeitem")).toHaveText([/main/, /samples/]);
  // Before any choice the first row is the tree's one Tab stop.
  await expect(row("k:cat_main")).toHaveAttribute("tabindex", "0");

  await typeSql(page, "SELECT * FROM ");
  await click("k:cat_main");
  await expect(row("k:cat_main").getByRole("treeitem")).toHaveText([/sales/, /ops/]);
  await click("s:sch_sales");
  await expect(row("s:sch_sales").getByRole("treeitem")).toHaveText([/order/, /daily totals/, /tax/]);
  // The reserved word goes in quoted; Enter on the focused row inserts it where the editor's cursor was.
  const order = row("o:tbl_order");
  await page.keyboard.press("ArrowDown");
  await expect(order).toBeFocused();
  await page.keyboard.press("Enter");
  const editor = page.getByRole("textbox", { name: "SQL statement" });
  await expect(editor).toHaveText("SELECT * FROM main.sales.`order`");

  // ArrowRight opens the table's columns (read from the object); a double click inserts one.
  await page.keyboard.press("ArrowRight");
  await expect(order.getByRole("treeitem")).toHaveCount(2);
  await order.locator('[data-key="c:tbl_order:amount"] .k-tree-item').dblclick();
  await expect(editor).toHaveText("SELECT * FROM main.sales.`order`amount");
});

test("a failed Show more keeps the tree's rows and Retry reads only the next page", async ({ page }) => {
  const stubs = await stubApi(page);
  await statements(page, {});
  const reads: (string | null)[] = [];
  let failNext = true;
  await page.route(
    (url) => url.pathname === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/catalogs",
    async (route: Route) => {
      const token = new URL(route.request().url()).searchParams.get("page_token");
      reads.push(token);
      if (token === null) return route.fulfill({ json: { items: [CATALOGS.items[0]], next_page_token: "c2" } });
      if (failNext)
        return route.fulfill({
          status: 503,
          json: { error: { code: "unavailable", message: "busy", support_id: "sup-tree-1" } },
        });
      return route.fulfill({ json: { items: [CATALOGS.items[1]] } });
    },
  );
  await page.goto("/w/acme/sql");
  await stubs.settled();
  const tree = page.getByRole("tree", { name: "Catalog" });
  await expect(tree.getByRole("treeitem")).toHaveText([/main/]);
  await tree.getByRole("button", { name: "Show more" }).click();
  await expect(tree.getByText("Could not read this level.")).toBeVisible();
  // The error line names its support id (rc.1 audit).
  await expect(tree.getByText("sup-tree-1")).toBeVisible();
  await expect(tree.getByRole("treeitem")).toHaveText([/main/]);
  failNext = false;
  await tree.getByRole("button", { name: "Retry" }).click();
  await expect(tree.getByRole("treeitem")).toHaveText([/main/, /samples/]);
  // The first page is never read again (the client's own retries of the failed page aside).
  expect(reads.filter((t) => t === null)).toHaveLength(1);
  expect(reads.slice(1).every((t) => t === "c2")).toBe(true);
});

test("a level whose first page holds nothing visible still offers Show more, and Enter on it reads on", async ({
  page,
}) => {
  const stubs = await stubApi(page);
  await statements(page, {});
  await page.route(
    (url) => url.pathname === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/catalogs/cat_samples/schemas",
    async (route: Route) => {
      const token = new URL(route.request().url()).searchParams.get("page_token");
      if (token === null) return route.fulfill({ json: { items: [], next_page_token: "s2" } });
      return route.fulfill({
        json: { items: [{ id: "sch_fleet", catalog: "cat_samples", name: "fleet", personal_of: null, comment: null }] },
      });
    },
  );
  await page.goto("/w/acme/sql");
  await stubs.settled();
  await typeSql(page, "SELECT 1");
  const tree = page.getByRole("tree", { name: "Catalog" });
  const samples = tree.locator('[data-key="k:cat_samples"]');
  await samples.locator(".k-tree-item").first().click();
  const more = samples.getByRole("button", { name: "Show more" });
  await expect(more).toBeVisible();
  await expect(samples.getByText("Nothing here you can use")).toHaveCount(0);
  // Enter on a button inside an open row is the button's, not the row's insert.
  await more.focus();
  await page.keyboard.press("Enter");
  await expect(samples.getByRole("treeitem")).toHaveText([/fleet/]);
  await expect(page.getByRole("textbox", { name: "SQL statement" })).toHaveText("SELECT 1");
});

test("without a compute a catalog row inserts nothing in the read-only editor", async ({ page }) => {
  await open(page, {}, { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes": { json: { items: [] } } });
  const editor = page.getByRole("textbox", { name: "SQL statement" });
  await expect(editor).toHaveAttribute("aria-readonly", "true");
  const before = await editor.textContent();
  const tree = page.getByRole("tree", { name: "Catalog" });
  await tree.locator('[data-key="k:cat_main"] .k-tree-item').first().dblclick();
  await tree.locator('[data-key="k:cat_main"]').focus();
  await page.keyboard.press("Enter");
  await page.waitForTimeout(200);
  expect(await editor.textContent()).toBe(before);
});

test("without a compute, typing over a selection leaves the read-only text as it is", async ({ page }) => {
  await open(page, {}, { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes": { json: { items: [] } } });
  const editor = page.getByRole("textbox", { name: "SQL statement" });
  await expect(editor).toHaveAttribute("aria-readonly", "true");
  const before = await editor.textContent();
  await editor.click();
  await page.keyboard.press("ControlOrMeta+a"); // the selection spans both lines of the starter
  await page.keyboard.type("x");
  await page.waitForTimeout(200);
  expect(await editor.textContent()).toBe(before);
});

test("hiding and showing the catalog keeps the keyboard focus on the toggle", async ({ page }) => {
  await open(page);
  await page.getByRole("complementary", { name: "Catalog" }).getByRole("button", { name: "Hide" }).focus();
  await page.keyboard.press("Enter");
  const show = page.getByRole("toolbar", { name: "Query actions" }).getByRole("button", { name: "Catalog" });
  await expect(show).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(
    page.getByRole("complementary", { name: "Catalog" }).getByRole("button", { name: "Hide" }),
  ).toBeFocused();
});

test("on a phone the catalog starts closed and opens above the editor", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page);
  await expect(page.getByRole("tree", { name: "Catalog" })).toHaveCount(0);
  await page.getByRole("toolbar", { name: "Query actions" }).getByRole("button", { name: "Catalog" }).click();
  const side = page.getByRole("complementary", { name: "Catalog" });
  await expect(side.getByRole("treeitem").first()).toBeVisible();
  const s = await side.boundingBox();
  const e = await page.getByRole("textbox", { name: "SQL statement" }).boundingBox();
  expect(s && e && s.y + s.height <= e.y && s.width > 300).toBe(true);
  // The choice is remembered: open again after a reload.
  await page.reload();
  await expect(page.getByRole("tree", { name: "Catalog" }).getByRole("treeitem").first()).toBeVisible();
});
