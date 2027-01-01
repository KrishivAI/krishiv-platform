// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Add data: a file into a table.
import { expect, test, type Page, type Request } from "@playwright/test";
import type { components } from "../src/lib/api/schema.gen";
import { TABLE_LOADS_SERVED } from "../src/lib/catalog/served";
import { NOW, stubApi, type Overrides } from "./stubs";
import { axe } from "./catalog-page";

test("while the server cannot load a file, Add data is not found and asks nothing", async ({ page }) => {
  test.skip(TABLE_LOADS_SERVED, "the table load routes are served");
  const stubs = await stubApi(page);
  await page.goto("/w/acme/catalog/__new-table?volume=main.raw.landing&path=incoming%2Forders.csv");
  await expect(page.getByRole("heading", { name: "Not found", level: 1 })).toBeVisible();
  await stubs.idle();
  expect(stubs.sent.filter((s) => /\/(table-loads|lookup|volumes)/.test(s.path))).toEqual([]);
});

test.describe("Add data", () => {
  test.skip(!TABLE_LOADS_SERVED, "WR1-e2: the table load routes are not served yet");
  const PAGE = "/w/acme/catalog/__new-table?volume=main.raw.landing&path=incoming%2Forders.csv";
  // 50 rows: placed_on is text to the engine, 2 of its values are not dates (rows 4 and 9); amount has cents.
  const ROWS = Array.from({ length: 50 }, (_, i) => [
    String(100231 + i),
    i === 3 ? "unknown" : i === 8 ? "n/a" : `2026-01-${String((i % 28) + 1).padStart(2, "0")}`,
    `${i + 1}.50`,
  ]);
  const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
  const RUN = {
    kind: "table.load",
    state: "succeeded",
    target: { type: "volume", id: "vol_landing" },
    created_at: NOW,
  };
  type ResultPage = components["schemas"]["ResultPage"];
  /** A page of a result as the server answers it, from each column's name and type. */
  const resultPage = (columns: [string, string][], rows: string[][], next?: string): ResultPage => ({
    columns: columns.map(([name, type]) => ({ name, type, nullable: true })),
    rows,
    limits: { rows: 1000, bytes: 1 << 20 },
    ...(next === undefined ? {} : { next_page_token: next }),
  });
  const VERSIONS = `GET ${W}/volumes/vol_landing/files/incoming%2Forders.csv/versions` as const;
  const version = (v: string) => ({ json: { versions: [{ version: v, size: 9, current: true, modified_at: NOW }] } });
  const SOURCE = { volume: "vol_landing", path: "incoming/orders.csv", version: "v7" };
  const CSV = { type: "csv", header: true, separator: ",", encoding: "utf8" };
  const API: Overrides = {
    [VERSIONS]: version("v7"),
    [`GET ${W}/operations/op_read`]: { json: { ...RUN, id: "op_read" } },
    [`GET ${W}/table-loads/op_read/preview`]: {
      // A CSV file is read as text: every other type is the page's proposal.
      json: resultPage(
        ["order_id", "placed_on", "amount"].map((name) => [name, "string"]),
        ROWS,
      ),
    },
    [`GET ${W}/operations/op_read_2`]: { json: { ...RUN, id: "op_read_2" } },
    [`GET ${W}/operations/op_write`]: { json: { ...RUN, id: "op_write" } },
    [`GET ${W}/lookup`]: { json: { items: [{ id: "tbl_orders", kind: "table", full_name: "main.raw.orders" }] } },
  };
  /** The page, with `POST table-loads` answering op_read (op_read_2 for a later preview) or op_write; each request kept. */
  async function openPage(page: Page, overrides: Overrides = {}, address = PAGE) {
    await page.clock.setFixedTime(new Date(NOW));
    const stubs = await stubApi(page, { ...API, ...overrides });
    const runs: Request[] = [];
    await page.route(
      (u) => u.pathname === `${W}/table-loads`,
      (route) => {
        runs.push(route.request());
        const preview = (route.request().postDataJSON() as { mode: string }).mode === "preview";
        const id = !preview ? "op_write" : runs.length === 1 ? "op_read" : "op_read_2";
        return route.fulfill({ status: 202, json: { ...RUN, state: "pending", id } });
      },
    );
    await page.route(
      (u) =>
        u.pathname === `${W}/lookup` &&
        u.searchParams.get("kind") === "volume" &&
        u.searchParams.get("name") === "main.raw.landing",
      async (route) => {
        stubs.sent.push({ method: "GET", path: `${W}/lookup`, request: route.request() });
        await route.fulfill({
          json: { items: [{ id: "vol_landing", kind: "volume", full_name: "main.raw.landing" }] },
        });
      },
    );
    // The lists of the tables and of the volumes a file can go to.
    await page.route(
      (u) => u.pathname.endsWith("/objects") && ["table", "volume"].includes(u.searchParams.get("kind") ?? ""),
      (route) => {
        const url = new URL(route.request().url());
        const here = url.pathname.includes("sch_sales");
        const item =
          url.searchParams.get("kind") === "table"
            ? { id: "tbl_orders", kind: "table", name: "orders", full_name: "main.raw.orders" }
            : { id: "vol_landing", kind: "volume", name: "landing", full_name: "main.raw.landing" };
        return route.fulfill({ json: { items: here ? [item] : [] } });
      },
    );
    await page.goto(address);
    await stubs.settled();
    return { stubs, runs };
  }
  const readFile = (page: Page) => page.getByRole("button", { name: "Check the columns" }).click();
  const misfits = (page: Page) => page.getByRole("radiogroup", { name: /placed_on/ });
  /** Reads the file and answers the column with misfits: the load can start. */
  async function toLoad(page: Page, choice: string) {
    await readFile(page);
    await misfits(page).getByLabel(choice).check();
  }
  /** Shows how the file was read, and a type to choose for each column. */
  const change = (page: Page) => page.getByRole("button", { name: "Change types" }).click();
  /** The button on the file's row: from the columns to the file, from the file to the start. */
  const changeFile = (page: Page) => page.getByRole("button", { name: "Change", exact: true }).click();
  const load = (page: Page) => page.getByRole("button", { name: "Load the file" });
  const heading = (page: Page, name: string) => expect(page.getByRole("heading", { level: 1, name })).toBeVisible();
  const EMPTY = "Leave them empty";
  const MAYBE = "It is not known whether the rows reached main.raw.orders.";
  const typeOf = (page: Page, column: string) => page.getByRole("combobox", { name: `Type of ${column}` });
  const table = (page: Page) => page.getByRole("textbox", { name: "Name", exact: true });

  const STORE = "http://store.test:9000";
  /** The upload of one file into the volume, and what the store answers. */
  function uploads(name: string, version_: string): Overrides {
    const files = `${W}/volumes/vol_landing/files`;
    return {
      [`GET ${files}/${name}/versions`]: version(version_),
      [`POST ${files}:upload`]: {
        status: 201,
        json: {
          handle: "fwh_1",
          file_id: "fil_1",
          expires_at: "2026-12-13T08:00:00Z",
          parts: [{ number: 1, url: `${STORE}/lake/${name}?partNumber=1`, headers: [] }],
        },
      },
      [`POST ${files}:complete`]: {
        json: { path: name, file_id: "fil_1", size: 3, version: version_, modified_at: NOW },
      },
      [`POST ${files}:abort`]: { status: 204, json: undefined },
    };
  }
  async function store(page: Page, put?: () => Promise<void>) {
    await page.route(`${STORE}/**`, async (route) => {
      const cors = {
        "access-control-allow-origin": (await route.request().headerValue("origin")) ?? "*",
        "access-control-allow-methods": "PUT",
        "access-control-allow-headers": "x-amz-checksum-sha256",
        "access-control-expose-headers": "ETag",
      };
      if (route.request().method() === "OPTIONS") return route.fulfill({ status: 204, headers: cors });
      await put?.();
      return route.fulfill({ status: 200, headers: { ...cors, etag: '"e1"' } });
    });
  }
  const pick = (page: Page, name: string) =>
    page
      .getByLabel("Choose a file", { exact: true })
      .and(page.locator("input"))
      .setInputFiles({ name, mimeType: "text/csv", buffer: Buffer.from("a,b") });

  test("preview: the current version read on the person's compute, types proposed, 2 rows that are not dates raised", async ({
    page,
  }) => {
    const { runs } = await openPage(page);
    await heading(page, "Add a file");
    await expect(page.getByText("orders.csv", { exact: true })).toBeVisible();
    await expect(page.getByText("In main.raw.landing")).toBeVisible();
    expect(runs).toHaveLength(0);
    await readFile(page);
    // The types are said; choosing them is one step away.
    await expect(page.getByRole("cell", { name: "decimal(10,2)", exact: true })).toBeVisible();
    await expect(typeOf(page, "placed_on")).toHaveCount(0);
    await axe(page);
    await change(page);
    await expect(typeOf(page, "placed_on")).toHaveValue("date");
    expect(runs.map((r) => r.postDataJSON() as unknown)).toEqual([
      { compute: "default", source: SOURCE, format: CSV, mode: "preview" },
    ]);
    await expect(typeOf(page, "order_id")).toHaveValue("bigint");
    await expect(typeOf(page, "amount")).toHaveValue("decimal(10,2)");
    const raised = page.getByRole("radiogroup", { name: "2 rows in placed_on do not read as date" });
    await expect(page.getByText("The first is “unknown” in row 4.")).toBeVisible();
    await expect(typeOf(page, "placed_on")).toHaveAttribute("aria-invalid", "true");
    await axe(page);
    await expect(load(page)).toBeDisabled();
    await expect(page.getByText("First choose what happens to the values that do not fit.")).toBeVisible();
    await raised.getByLabel("Stop, and load nothing").check();
    await expect(page.getByText("Correct the file, then choose it again.")).toBeVisible();
    await expect(load(page)).toBeDisabled();
    await raised.getByLabel(EMPTY).check();
    await expect(load(page)).toBeEnabled();
    // A type the values fit needs no choice; another option reads the file again before going on.
    await typeOf(page, "placed_on").selectOption("string");
    await expect(raised).toHaveCount(0);
    await page.getByLabel("First row holds the column names").uncheck();
    await expect(load(page)).toBeDisabled();
    await expect(page.getByRole("button", { name: "Read the file again" })).toBeVisible();
  });

  test("the keyboard's place follows the page when the pressed button goes away", async ({ page }) => {
    await openPage(page);
    const at = (name: string) => expect(page.getByRole("heading", { level: 1, name })).toBeFocused();
    await page.getByRole("button", { name: "Check the columns" }).focus();
    await page.keyboard.press("Enter");
    await at("Check the columns");
    await misfits(page).getByLabel(EMPTY).check();
    await load(page).focus();
    await page.keyboard.press("Enter");
    await at("File loaded");
    await page.getByRole("button", { name: "Load another file" }).focus();
    await page.keyboard.press("Enter");
    await at("Add data");
  });

  test("a turned tablet or a resized window keeps what was read and chosen", async ({ page }) => {
    const { runs } = await openPage(page);
    await table(page).fill("orders_kept");
    await toLoad(page, EMPTY);
    for (const width of [1024, 800, 360, 1280]) {
      await page.setViewportSize({ width, height: 900 });
      await expect(page.getByLabel(EMPTY), String(width)).toBeChecked();
      await expect(page.getByText("Goes into main.raw.orders_kept"), String(width)).toBeVisible();
      await expect(load(page), String(width)).toBeEnabled();
    }
    expect(runs).toHaveLength(1);
  });

  test("going back to the file and on again keeps the columns and the answers, and reads nothing twice", async ({
    page,
  }) => {
    const { runs } = await openPage(page);
    await toLoad(page, EMPTY);
    await changeFile(page);
    await table(page).fill("orders_2");
    await readFile(page);
    await expect(page.getByText("Goes into main.raw.orders_2")).toBeVisible();
    await expect(page.getByLabel(EMPTY)).toBeChecked();
    expect(runs).toHaveLength(1);
  });

  test("reading again with other options shows the new columns, not the first read's", async ({ page }) => {
    const { runs } = await openPage(page, {
      [`GET ${W}/table-loads/op_read_2/preview`]: {
        json: resultPage([["only", "string"]], [["  "], ["12"], ["13"]]),
      },
    });
    await readFile(page);
    await change(page);
    await expect(typeOf(page, "order_id")).toBeVisible();
    await page.getByLabel("Separator").selectOption({ label: "Semicolon" });
    await page.getByRole("button", { name: "Read the file again" }).click();
    await change(page);
    await expect(typeOf(page, "only")).toHaveValue("bigint");
    await expect(typeOf(page, "order_id")).toHaveCount(0);
    await expect(page.getByRole("radiogroup", { name: "1 row in only does not read as bigint" })).toBeVisible();
    expect(runs[1]?.postDataJSON()).toMatchObject({ mode: "preview", format: { ...CSV, separator: ";" } });
  });

  const RESULT = `${W}/table-loads/op_read/preview`;
  /** The read's result in pages: `answer` gets each page token asked for, after it is recorded. */
  async function resultPages(page: Page, answer: (token: string | null) => { status?: number; json: unknown }) {
    const tokens: (string | null)[] = [];
    await page.route(
      (u) => u.pathname === RESULT,
      (route) => {
        const token = new URL(route.request().url()).searchParams.get("page_token");
        tokens.push(token);
        return route.fulfill(answer(token));
      },
    );
    return tokens;
  }

  test("a result page that fails is asked for once, and Retry asks for it again", async ({ page }) => {
    await openPage(page);
    let down = true;
    const tokens = await resultPages(page, (token) => {
      if (token === null) return { json: resultPage([["n", "string"]], [["1"]], "p2") };
      if (down)
        return { status: 503, json: { error: { code: "unavailable", message: "Try later.", support_id: "stub-503" } } };
      return { json: resultPage([["n", "string"]], [["2"]]) };
    });
    await readFile(page);
    const failed = page.getByRole("alert").filter({ hasText: "Try later." });
    await expect(failed).toBeVisible();
    // Long enough for a loop of requests to show.
    await page.waitForTimeout(500);
    expect(tokens).toEqual([null, "p2"]);
    down = false;
    await failed.getByRole("button", { name: "Try again" }).click();
    await change(page);
    await expect(typeOf(page, "n")).toHaveValue("bigint");
    expect(tokens).toEqual([null, "p2", "p2"]);
  });

  test("a preview the server no longer keeps: Retry reads the file again", async ({ page }) => {
    const { runs } = await openPage(page);
    const tokens = await resultPages(page, () => ({
      status: 410,
      json: {
        error: {
          code: "not_found",
          class: "KRISHIV_STATEMENT_EXPIRED",
          message: "This query's result is no longer kept. Run it again.",
          support_id: "stub-410",
        },
      },
    }));
    await readFile(page);
    const failed = page.getByRole("alert").filter({ hasText: "This query's result is no longer kept." });
    await expect(failed).toBeVisible();
    expect(tokens).toEqual([null]);
    expect(runs).toHaveLength(1);
    await failed.getByRole("button", { name: "Try again" }).click();
    await expect.poll(() => runs.length).toBe(2);
    expect(runs[1]?.postDataJSON()).toMatchObject({ mode: "preview" });
  });

  test("another file chosen while the first one's reading starts is read itself, and the first is dropped", async ({
    page,
  }) => {
    await store(page);
    const { runs } = await openPage(page, uploads("other.csv", "v9"));
    let release = () => {};
    const held = new Promise<void>((done) => (release = done));
    let asked = false;
    await page.route(
      (u) => u.pathname.endsWith("/files/incoming%2Forders.csv/versions"),
      async (route) => {
        asked = true;
        await held;
        await route.fulfill(version("v7"));
      },
    );
    await readFile(page);
    await expect.poll(() => asked).toBe(true);
    await changeFile(page);
    await changeFile(page);
    await pick(page, "other.csv");
    await readFile(page);
    await change(page);
    await expect(typeOf(page, "order_id")).toBeVisible();
    const late = page.waitForResponse((r) => r.url().endsWith("orders.csv/versions?page_size=1"));
    release();
    await late;
    await page.waitForTimeout(300);
    expect(runs.map((r) => (r.postDataJSON() as { source: unknown }).source)).toEqual([
      { volume: "vol_landing", path: "other.csv", version: "v9" },
    ]);
    await expect(typeOf(page, "order_id")).toBeVisible();
    await expect(page.getByRole("alert")).toHaveCount(0);
  });

  /** Holds the lookup of a volume until the test lets it go, then answers with these items. */
  async function holdLookup(page: Page, name: string, items: unknown[]) {
    let release = () => {};
    const held = new Promise<void>((done) => (release = done));
    const seen = { asked: false };
    const of = (u: URL) => u.pathname === `${W}/lookup` && u.searchParams.get("name") === name;
    await page.route(of, async (route) => {
      seen.asked = true;
      await held;
      await route.fulfill({ json: { items } });
    });
    return async () => {
      const late = page.waitForResponse((r) => of(new URL(r.url())));
      expect(seen.asked).toBe(true);
      release();
      await late;
    };
  }

  test("a file chosen while the volume of the first one is looked up is the only one read", async ({ page }) => {
    await store(page);
    const { runs } = await openPage(page, uploads("other.csv", "v9"), "/w/acme/catalog/__new-table");
    const letGo = await holdLookup(page, "main.raw.slow", [
      { id: "vol_slow", kind: "volume", full_name: "main.raw.slow" },
    ]);
    const lookup = page.waitForRequest((r) => r.url().includes("main.raw.slow") && r.url().includes("/lookup?"));
    await page.goto("/w/acme/catalog/__new-table?volume=main.raw.slow&path=a.csv");
    await lookup;
    await readFile(page);
    await changeFile(page);
    await changeFile(page);
    await pick(page, "other.csv");
    await page.getByLabel("Keep the file in").selectOption({ label: "main.raw.landing" });
    await readFile(page);
    await letGo();
    await change(page);
    await expect(typeOf(page, "order_id")).toBeVisible();
    await page.waitForTimeout(300);
    expect(runs.map((r) => (r.postDataJSON() as { source: unknown }).source)).toEqual([
      { volume: "vol_landing", path: "other.csv", version: "v9" },
    ]);
  });

  test("a late answer about the file before does not take away the error about this one", async ({ page }) => {
    await openPage(page);
    const letGo = await holdLookup(page, "main.raw.slow", []);
    const lookup = page.waitForRequest((r) => r.url().includes("main.raw.slow") && r.url().includes("/lookup?"));
    await page.goto("/w/acme/catalog/__new-table?volume=main.raw.slow&path=a.csv");
    await lookup;
    await changeFile(page);
    await pick(page, "notes.txt");
    const alert = page.getByRole("alert");
    await expect(alert).toHaveText("notes.txt cannot be loaded. Choose a CSV, JSON or Parquet file.");
    await letGo();
    await page.waitForTimeout(300);
    await expect(alert).toHaveText("notes.txt cannot be loaded. Choose a CSV, JSON or Parquet file.");
  });

  test("another file gets a table of its own: the name and the table of the file before are not kept", async ({
    page,
  }) => {
    await openPage(page);
    await table(page).fill("mine");
    await page.getByLabel("A table I have").check();
    await page.getByLabel("Table", { exact: true }).selectOption("main.raw.orders");
    await changeFile(page);
    await pick(page, "other.csv");
    await expect(page.getByLabel("A new table")).toBeChecked();
    await expect(table(page)).toHaveValue("other");
  });

  test("1,000 rows are enough for the columns although the result goes on", async ({ page }) => {
    await openPage(page);
    const rows = Array.from({ length: 1000 }, (_, i) => [String(i)]);
    const tokens = await resultPages(page, () => ({
      json: resultPage([["n", "string"]], rows, "p2"),
    }));
    await readFile(page);
    await change(page);
    await expect(typeOf(page, "n")).toHaveValue("bigint");
    expect(tokens).toEqual([null]);
  });

  test("the query after the load names a table with a space or a dot in its name", async ({ page }) => {
    await openPage(page);
    await table(page).fill("daily orders.v2");
    await toLoad(page, EMPTY);
    await load(page).click();
    await heading(page, "File loaded");
    await expect(page.getByRole("link", { name: "Query the table" })).toHaveAttribute(
      "href",
      `/w/acme/sql?from=${encodeURIComponent("main.raw.`daily orders.v2`")}`,
    );
  });

  test("a new table: the page says what the request asks, sent with an Idempotency-Key, and what to do next", async ({
    page,
  }) => {
    const { runs } = await openPage(page);
    await expect(page.getByLabel("A new table")).toBeChecked();
    await expect(page.getByLabel("Schema", { exact: true })).toHaveValue('["main","raw"]');
    await expect(table(page)).toHaveValue("orders");
    await axe(page);
    await toLoad(page, EMPTY);
    await expect(page.getByText("Goes into main.raw.orders")).toBeVisible();
    await axe(page);
    await load(page).click();
    await heading(page, "File loaded");
    await expect(page.getByRole("status")).toContainText("The rows are in main.raw.orders");
    await expect(page.getByRole("status")).toContainText("Values that did not fit were left empty in placed_on.");
    for (const [name, href] of [
      ["Query the table", "/w/acme/sql?from=main.raw.orders"],
      ["Open the table", "/w/acme/catalog/main/raw/orders"],
      ["Give access", "/w/acme/catalog/main/raw/orders?tab=grants"],
    ] as const)
      await expect(page.getByRole("link", { name })).toHaveAttribute("href", href);
    await expect(load(page)).toHaveCount(0);
    await axe(page);
    expect(runs).toHaveLength(2);
    expect(runs[1]?.postDataJSON()).toEqual({
      compute: "default",
      source: SOURCE,
      format: CSV,
      mode: "create",
      target: { catalog: "main", schema: "raw", table: "orders" },
      columns: [
        { name: "order_id", type: "bigint", misfit: "fail" },
        { name: "placed_on", type: "date", misfit: "empty" },
        { name: "amount", type: "decimal(10,2)", misfit: "fail" },
      ],
    });
    expect(runs[1]?.headers()["idempotency-key"]).toBeTruthy();
    await page.getByRole("button", { name: "Load another file" }).click();
    await heading(page, "Add data");
    await expect(page).toHaveURL(/__new-table$/);
    expect(runs).toHaveLength(2);
  });

  test("the rows added are counted when the server says how many", async ({ page }) => {
    await openPage(page, {
      [`GET ${W}/operations/op_write`]: {
        json: { ...RUN, id: "op_write", progress: { step: "done", rows: 128400, table: "main.raw.orders" } },
      },
    });
    await toLoad(page, "Make the column text");
    await load(page).click();
    await expect(page.getByRole("heading", { name: "128,400 rows added to main.raw.orders" })).toBeVisible();
    await expect(page.getByText("Values that did not fit", { exact: false })).toHaveCount(0);
  });

  type ErrorBody = components["schemas"]["ErrorBody"]["error"];
  const failedWrite = (error: Omit<ErrorBody, "support_id">): Overrides => ({
    [`GET ${W}/operations/op_write`]: {
      json: { ...RUN, id: "op_write", state: "failed", error: { ...error, support_id: "stub-load" } },
    },
  });

  test("a row over the page limit is said under the columns", async ({ page }) => {
    await openPage(page);
    await resultPages(page, (token) => ({
      json:
        token === null
          ? { ...resultPage([["n", "string"]], [["1"]], "p2"), oversized_row: true }
          : resultPage([["n", "string"]], [["2"]]),
    }));
    await readFile(page);
    await expect(page.getByText("At least one of the rows read is larger than 16 MiB.")).toBeVisible();
  });

  test("a load that ended in a state the page does not know: not asked again, and not offered again", async ({
    page,
  }) => {
    const { stubs, runs } = await openPage(page, {
      [`GET ${W}/operations/op_write`]: { json: { ...RUN, id: "op_write", state: "expired", finished_at: NOW } },
    });
    await toLoad(page, EMPTY);
    await load(page).click();
    await expect(page.getByText(MAYBE)).toBeVisible();
    await expect(load(page)).toHaveCount(0);
    // Longer than the pause between two reads of an operation.
    await page.waitForTimeout(1_500);
    expect(stubs.sent.filter((s) => s.path.endsWith("/operations/op_write"))).toHaveLength(1);
    expect(runs).toHaveLength(2);
  });

  test("a failed load shows the server's sentence and keeps the columns; a retry is a new load", async ({ page }) => {
    const { runs } = await openPage(
      page,
      failedWrite({
        code: "invalid_request",
        class: "CAST_INVALID_INPUT",
        message: "The value 'soon' cannot be cast to DATE.",
      }),
    );
    await toLoad(page, "Make the column text");
    await expect(page.getByRole("cell", { name: "string", exact: true })).toBeVisible();
    await load(page).click();
    await heading(page, "File not loaded");
    const alert = page.getByRole("alert");
    await expect(alert).toContainText("The value 'soon' cannot be cast to DATE.");
    await expect(alert).toContainText("No rows were loaded, and the file is kept in main.raw.landing.");
    await expect(alert.getByRole("button", { name: "Choose another file" })).toBeVisible();
    await page.getByText("Details for support").click();
    await expect(page.getByText("CAST_INVALID_INPUT stub-load op_write")).toBeVisible();
    await axe(page);
    await alert.getByRole("button", { name: "Back to the columns" }).click();
    await expect(page.getByRole("cell", { name: "string", exact: true })).toBeVisible();
    await load(page).click();
    await expect.poll(() => runs.length).toBe(3);
    const keys = runs.slice(1).map((r) => r.headers()["idempotency-key"]);
    expect(keys[0]).not.toBe(keys[1]);
  });

  test("an answer that never came: the retry sends the same load with the same key", async ({ page }) => {
    await openPage(page);
    await toLoad(page, EMPTY);
    const sent: (string | undefined)[] = [];
    await page.route(
      (u) => u.pathname === `${W}/table-loads`,
      (route) => {
        sent.push(`${route.request().headers()["idempotency-key"] ?? ""} ${route.request().postData() ?? ""}`);
        if (sent.length === 1) return route.abort("connectionreset");
        // A refusal before the server looks at the key says nothing about the first request.
        if (sent.length === 2)
          return route.fulfill({
            status: 429,
            json: { error: { code: "rate_limited", message: "Too many requests.", support_id: "stub-429" } },
          });
        return route.fulfill({ status: 202, json: { ...RUN, id: "op_write" } });
      },
    );
    await load(page).click();
    // The load may have been taken: it is not made another one by an edit, nor after a retry that is refused.
    const heldAsSent = async () => {
      await expect(page.getByLabel(EMPTY)).toBeDisabled();
      await expect(page.getByRole("button", { name: "Change types" })).toBeDisabled();
      await expect(page.getByRole("button", { name: "Change", exact: true })).toHaveCount(0);
      await expect(page.getByText(MAYBE)).toBeVisible();
      await expect(page.getByRole("link", { name: "Open the table" })).toBeVisible();
    };
    const alert = page.getByRole("alert");
    await expect(alert).toBeVisible();
    await heldAsSent();
    await alert.getByRole("button", { name: "Try again" }).click();
    await expect(alert).toContainText("Too many requests.");
    await heldAsSent();
    await load(page).click();
    await expect(page.getByText("The rows are in main.raw.orders")).toBeVisible();
    expect(sent).toHaveLength(3);
    expect(new Set(sent).size).toBe(1);
  });

  for (const [what, path] of [
    ["start", `${W}/table-loads`],
    ["status", `${W}/operations/op_write`],
  ] as const)
    test(`a load whose ${what} has no answer can be left: the page says it may be there`, async ({ page }) => {
      await openPage(page);
      await toLoad(page, EMPTY);
      await page.route(
        (u) => u.pathname === path,
        (route) =>
          route.fulfill({
            status: 503,
            json: { error: { code: "unavailable", message: "Try later.", support_id: "stub-503" } },
          }),
      );
      await load(page).click();
      await expect(page.getByText(MAYBE)).toBeVisible();
      await page.getByRole("button", { name: "Start over" }).click();
      await heading(page, "Add data");
      await expect(page.getByText("It is not known", { exact: false })).toHaveCount(0);
    });

  test("a load the server refused can be changed and sent again", async ({ page }) => {
    await openPage(page);
    await toLoad(page, EMPTY);
    await page.route(
      (u) => u.pathname === `${W}/table-loads`,
      (route) =>
        route.fulfill({
          status: 409,
          json: {
            error: {
              code: "conflict",
              class: "KRISHIV_CONFLICT",
              message: "The table exists.",
              support_id: "stub-409",
            },
          },
        }),
    );
    await load(page).click();
    await expect(page.getByRole("alert")).toBeVisible();
    await expect(page.getByRole("button", { name: "Start over" })).toHaveCount(0);
    await changeFile(page);
    await table(page).fill("orders_2");
    await readFile(page);
    await expect(load(page)).toBeEnabled();
  });

  test("a file changed since the preview is not loaded: it is read again and its columns checked", async ({ page }) => {
    const { runs } = await openPage(page, {
      ...failedWrite({ code: "conflict", class: "KRISHIV_FILE_CHANGED", message: "The file changed." }),
      [`GET ${W}/table-loads/op_read_2/preview`]: API[`GET ${W}/table-loads/op_read/preview`],
    });
    await toLoad(page, EMPTY);
    await load(page).click();
    const alert = page.getByRole("alert");
    await expect(alert).toContainText("The file changed after you read it, so nothing was loaded.");
    await expect(load(page)).toHaveCount(0);
    await page.route(
      (u) => u.pathname.endsWith("/versions"),
      (route) => route.fulfill(version("v8")),
    );
    await alert.getByRole("button", { name: "Read the file again" }).click();
    await expect.poll(() => runs.length).toBe(3);
    expect(runs[2]?.postDataJSON()).toMatchObject({ mode: "preview", source: { ...SOURCE, version: "v8" } });
    await expect(misfits(page)).toBeVisible();
    await expect(load(page)).toBeDisabled();
  });

  test("an outcome nobody knows sends the person to the table, not to a second load", async ({ page }) => {
    const { runs } = await openPage(
      page,
      failedWrite({ code: "unavailable", class: "KRISHIV_LOAD_OUTCOME_UNKNOWN", message: "The outcome is unknown." }),
    );
    await page.getByLabel("A table I have").check();
    await page.getByLabel("Table", { exact: true }).selectOption("main.raw.orders");
    await toLoad(page, EMPTY);
    await load(page).click();
    await heading(page, "It is not known whether the file was loaded");
    const alert = page.getByRole("alert");
    await expect(alert).toContainText(MAYBE);
    await expect(alert.getByRole("link", { name: "Open the table" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/main/raw/orders",
    );
    await expect(load(page)).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Back to the columns" })).toHaveCount(0);
    expect(runs[1]?.postDataJSON()).toMatchObject({
      mode: "append",
      target: { catalog: "main", schema: "raw", table: "orders" },
    });
    // Starting over is the person's own decision.
    await alert.getByRole("button", { name: "Start over" }).click();
    await heading(page, "Add data");
    expect(runs).toHaveLength(2);
  });

  test("while a load runs, the page says what it does and offers nothing that changes it", async ({ page }) => {
    await openPage(page);
    await toLoad(page, EMPTY);
    let over = false;
    await page.route(
      (u) => u.pathname === `${W}/operations/op_write`,
      (route) =>
        over
          ? route.fallback()
          : route.fulfill({ json: { ...RUN, id: "op_write", state: "running", progress: { step: "append" } } }),
    );
    await load(page).click();
    await heading(page, "Loading");
    await expect(page.getByRole("status")).toHaveText("Adding the rows…");
    await expect(page.getByText("Into main.raw.orders")).toBeVisible();
    await expect(page.getByRole("main").getByRole("button")).toHaveCount(0);
    over = true;
    await heading(page, "File loaded");
  });

  test("a column of a type a load cannot write is shown, named as left out, and not sent", async ({ page }) => {
    const { runs } = await openPage(page, {
      [`GET ${W}/table-loads/op_read/preview`]: {
        json: resultPage(
          [
            ["id", "bigint"],
            ["photo", "binary"],
          ],
          [["1", "AAE="]],
        ),
      },
    });
    await readFile(page);
    await change(page);
    await expect(typeOf(page, "id")).toHaveValue("bigint");
    await expect(typeOf(page, "photo")).toHaveCount(0);
    await expect(page.getByText("binary, left out")).toBeVisible();
    await expect(page.getByText("1 column is left out", { exact: false })).toContainText("photo");
    await load(page).click();
    await expect.poll(() => runs.length).toBe(2);
    expect(runs[1]?.postDataJSON()).toMatchObject({ columns: [{ name: "id", type: "bigint", misfit: "fail" }] });
  });

  test("a file the volume holds no version of is not read", async ({ page }) => {
    const { runs } = await openPage(page, { [VERSIONS]: { json: { versions: [] } } });
    await readFile(page);
    await expect(page.getByRole("alert")).toHaveText("The file is no longer in the volume. Choose it again.");
    expect(runs).toHaveLength(0);
  });

  const START = "/w/acme/catalog/__new-table";

  test("a file of this computer: uploaded to the volume chosen, then checked, and the address names it", async ({
    page,
  }) => {
    await store(page);
    const { stubs, runs } = await openPage(page, uploads("orders.csv", "v1"), START);
    await axe(page);
    await pick(page, "orders.csv");
    await heading(page, "Add a file");
    // Nothing is sent before the person goes on.
    expect(stubs.sent.filter((s) => s.path.includes(":upload"))).toHaveLength(0);
    await page.getByLabel("Keep the file in").selectOption({ label: "main.raw.landing" });
    await expect(page.getByLabel("Schema", { exact: true })).toHaveValue('["main","raw"]');
    await readFile(page);
    await change(page);
    await expect(typeOf(page, "placed_on")).toHaveValue("date");
    await expect(page).toHaveURL(/\?volume=main\.raw\.landing&path=orders\.csv$/);
    expect(stubs.sent.filter((s) => s.path.endsWith("/files:complete"))).toHaveLength(1);
    expect(runs[0]?.postDataJSON()).toMatchObject({
      source: { volume: "vol_landing", path: "orders.csv", version: "v1" },
    });
    // The volume is looked up as a volume: a table of that name is not an answer.
    const kinds = stubs.sent
      .filter((s) => s.path === `${W}/lookup`)
      .map((s) => new URL(s.request.url()).searchParams.get("kind"));
    expect([...new Set(kinds)]).toEqual(["volume"]);
  });

  test("an upload can be stopped, and going on sends the file again", async ({ page }) => {
    let release = () => {};
    let held: Promise<void> | undefined = new Promise<void>((done) => (release = done));
    await store(page, async () => {
      await held;
    });
    const { runs } = await openPage(page, uploads("orders.csv", "v1"), START);
    await pick(page, "orders.csv");
    await page.getByLabel("Keep the file in").selectOption({ label: "main.raw.landing" });
    await readFile(page);
    await expect(page.getByText("Uploading orders.csv: 0%")).toBeVisible();
    await expect(table(page)).toBeDisabled();
    await page.getByRole("button", { name: "Stop", exact: true }).click();
    await expect(page.getByText("Uploading", { exact: false })).toHaveCount(0);
    await expect(page.getByRole("alert")).toHaveCount(0);
    expect(runs).toHaveLength(0);
    held = undefined;
    release();
    await readFile(page);
    await expect(misfits(page)).toBeVisible();
    expect(runs).toHaveLength(1);
  });

  test("while the volume makes the file there is no Stop, and leaving the page then ends it there", async ({
    page,
  }) => {
    let release = () => {};
    const held = new Promise<void>((done) => (release = done));
    await store(page);
    const { stubs, runs } = await openPage(page, uploads("orders.csv", "v1"), START);
    let completing = 0;
    let done = () => {};
    const answered = new Promise<void>((d) => (done = d));
    await page.route(
      (u) => u.pathname.endsWith("/files:complete"),
      async (route) => {
        completing++;
        await held;
        // Leaving may have ended the request already.
        await route.fallback().catch(() => undefined);
        done();
      },
    );
    await pick(page, "orders.csv");
    await page.getByLabel("Keep the file in").selectOption({ label: "main.raw.landing" });
    await readFile(page);
    await expect(page.getByText("Storing orders.csv…")).toBeVisible();
    await expect.poll(() => completing).toBe(1);
    await expect(page.getByRole("button", { name: "Stop", exact: true })).toHaveCount(0);
    await page.getByRole("link", { name: "Data", exact: true }).first().click();
    await expect(page).toHaveURL("/w/acme/catalog");
    release();
    await answered;
    await stubs.settled();
    // The next page's address stays its own, and no preview starts.
    await expect(page).toHaveURL("/w/acme/catalog");
    expect(runs).toHaveLength(0);
  });

  test("what is missing is said at its field, which gets the keyboard", async ({ page }) => {
    const { runs } = await openPage(page);
    await table(page).fill("");
    await readFile(page);
    await expect(page.getByText("Give the table a name.")).toBeVisible();
    await expect(table(page)).toBeFocused();
    await page.getByLabel("A table I have").check();
    await readFile(page);
    await expect(page.getByText("Choose a table.")).toBeVisible();
    await expect(page.getByLabel("Table", { exact: true })).toBeFocused();
    expect(runs).toHaveLength(0);
  });

  test("a new table goes to the schema the page was opened from", async ({ page }) => {
    await openPage(page, {}, `${START}?into=main.ops`);
    await pick(page, "devices.csv");
    await expect(page.getByLabel("Schema", { exact: true })).toHaveValue('["main","ops"]');
    await expect(table(page)).toHaveValue("devices");
  });

  test("a link to a file outside the volume, or to no volume, shows the start with the reason and reads nothing", async ({
    page,
  }) => {
    const { runs } = await openPage(page);
    const thrown: string[] = [];
    page.on("pageerror", (e) => thrown.push(String(e)));
    await page.goto(`${START}?volume=main.raw.landing&path=..%2Fother%2Fx.csv`);
    await expect(page.getByRole("alert")).toHaveText(
      "Name a file inside the volume: a path cannot have . or .. parts.",
    );
    await heading(page, "Add data");
    await page.goto(`${START}?volume=main.raw.orders&path=x.csv`);
    await expect(page.getByRole("alert")).toHaveText("main.raw.orders is not a volume you can use.");
    await heading(page, "Add data");
    expect(thrown).toEqual([]);
    expect(runs).toHaveLength(0);
  });
});
