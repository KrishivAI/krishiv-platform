// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Load data: a file into a table.
import { expect, test, type Page, type Request } from "@playwright/test";
import type { components } from "../src/lib/api/schema.gen";
import { TABLE_LOADS_SERVED } from "../src/lib/catalog/served";
import { NOW, stubApi, type Overrides } from "./stubs";
import { axe } from "./catalog-page";

test("while the server cannot load a file, Load data is not found and asks nothing", async ({ page }) => {
  test.skip(TABLE_LOADS_SERVED, "the table load routes are served");
  const stubs = await stubApi(page);
  await page.goto("/w/acme/catalog/__new-table?volume=main.raw.landing&path=incoming%2Forders.csv");
  await expect(page.getByRole("heading", { name: "Not found", level: 1 })).toBeVisible();
  await stubs.idle();
  expect(stubs.sent.filter((s) => /\/(table-loads|lookup|volumes)/.test(s.path))).toEqual([]);
});

test.describe("Load data", () => {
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
  async function openPage(page: Page, overrides: Overrides = {}) {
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
    await page.goto(PAGE);
    await stubs.settled();
    return { stubs, runs };
  }
  const readFile = (page: Page) => page.getByRole("button", { name: "Read the first 1,000 rows" }).click();
  /** Reads the file and answers the column with misfits: the load can start. */
  async function toLoad(page: Page, choice: string) {
    await readFile(page);
    await page
      .getByRole("group", { name: /placed_on/ })
      .getByLabel(choice)
      .check();
  }
  /** Shows how the file was read and a type to choose above each column. */
  const change = (page: Page) => page.getByRole("button", { name: "Change columns" }).click();
  const facts = (page: Page) => page.getByRole("region", { name: "Before you start" });
  const create = (page: Page) => page.getByRole("button", { name: "Create the table" });
  const onSource = (page: Page) =>
    expect(page.getByRole("listitem").filter({ hasText: "Source" })).toHaveAttribute("aria-current", "step");
  const EMPTY = "Keep the column date; those 2 become empty";
  const typeOf = (page: Page, column: string) => page.getByRole("combobox", { name: `Type of ${column}` });

  test("preview: the current version read on the person's compute, types proposed, 2 rows that are not dates raised", async ({
    page,
  }) => {
    const { runs } = await openPage(page);
    await expect(page.getByText("incoming/orders.csv in main.raw.landing", { exact: true })).toBeVisible();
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
    const raised = page.getByRole("group", { name: /2 rows in placed_on do not read as date/ });
    await expect(raised).toContainText('(for example "unknown" in row 4)');
    await expect(typeOf(page, "placed_on")).toHaveAttribute("aria-invalid", "true");
    await expect(page.getByRole("cell", { name: "unknown does not read as date" })).toBeVisible();
    await expect(page.getByText("Showing 50 of the 50 rows read.", { exact: false })).toBeVisible();
    await axe(page);
    await expect(create(page)).toBeDisabled();
    await raised.getByLabel("Stop; I will fix the file").check();
    await expect(page.getByText("Stopped: fix the file")).toBeVisible();
    await expect(create(page)).toBeDisabled();
    await raised.getByLabel("Keep the column date; those 2 become empty").check();
    await expect(create(page)).toBeEnabled();
    // A type the values fit needs no choice; another option reads the file again before going on.
    await typeOf(page, "placed_on").selectOption("string");
    await expect(raised).toHaveCount(0);
    await page.getByLabel("First row holds the column names").uncheck();
    await expect(create(page)).toBeDisabled();
    await expect(page.getByRole("button", { name: "Read again with these options" })).toBeVisible();
  });

  test("the keyboard's place follows the page when the pressed button goes away", async ({ page }) => {
    await openPage(page);
    await page.getByRole("button", { name: "Read the first 1,000 rows" }).focus();
    await page.keyboard.press("Enter");
    await expect(page.locator("#nt-preview")).toBeFocused();
    await page
      .getByRole("group", { name: /placed_on/ })
      .getByLabel(EMPTY)
      .check();
    await create(page).focus();
    await page.keyboard.press("Enter");
    await expect(page.locator("#nt-after")).toBeFocused();
    await page.getByRole("button", { name: "Load another file" }).focus();
    await page.keyboard.press("Enter");
    await expect(page.locator("#nt-volume")).toBeFocused();
  });

  test("a turned tablet or a resized window keeps what was read and chosen", async ({ page }) => {
    const { runs } = await openPage(page);
    await toLoad(page, EMPTY);
    await page.getByLabel("Table", { exact: true }).fill("orders_kept");
    for (const width of [1024, 800, 360, 1280]) {
      await page.setViewportSize({ width, height: 900 });
      await expect(page.getByLabel(EMPTY), String(width)).toBeChecked();
      await expect(page.getByLabel("Table", { exact: true }), String(width)).toHaveValue("orders_kept");
      await expect(create(page), String(width)).toBeEnabled();
    }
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
    await page.getByRole("button", { name: "Read again with these options" }).click();
    await expect(typeOf(page, "only")).toHaveValue("bigint");
    await expect(typeOf(page, "order_id")).toHaveCount(0);
    await expect(page.getByRole("group", { name: /1 row in only does not read as bigint/ })).toBeVisible();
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
    const { runs } = await openPage(page, {
      [`GET ${W}/volumes/vol_landing/files/other.csv/versions`]: version("v9"),
    });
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
    await page.getByRole("button", { name: "Choose another file" }).click();
    await page.getByLabel("Or a file already in the volume").fill("other.csv");
    await page.getByRole("button", { name: "Use this file" }).click();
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

  test("a second file named while the first one's volume is looked up is the only one read", async ({ page }) => {
    const { runs } = await openPage(page, {
      [`GET ${W}/volumes/vol_second/files/other.csv/versions`]: version("v9"),
    });
    const volume = (id: string, name: string) => [{ id, kind: "volume", full_name: name }];
    const first = await holdLookup(page, "main.raw.landing", volume("vol_landing", "main.raw.landing"));
    const second = await holdLookup(page, "main.raw.second", volume("vol_second", "main.raw.second"));
    await page.goto("/w/acme/catalog/__new-table");
    for (const [name, file] of [
      ["main.raw.landing", "incoming/orders.csv"],
      ["main.raw.second", "other.csv"],
    ] as const) {
      const lookup = page.waitForRequest((r) => r.url().includes("/lookup?") && r.url().includes(name));
      await page.getByLabel("Volume", { exact: true }).fill(name);
      await page.getByLabel("Or a file already in the volume").fill(file);
      await page.getByRole("button", { name: "Use this file" }).click();
      await lookup;
    }
    await first();
    await page.waitForTimeout(300);
    await second();
    await change(page);
    await expect(typeOf(page, "order_id")).toBeVisible();
    expect(runs.map((r) => (r.postDataJSON() as { source: unknown }).source)).toEqual([
      { volume: "vol_second", path: "other.csv", version: "v9" },
    ]);
  });

  test("a late answer about the file before does not take away the error about this one", async ({ page }) => {
    await openPage(page);
    const letGo = await holdLookup(page, "main.raw.slow", []);
    const lookup = page.waitForRequest((r) => r.url().includes("main.raw.slow") && r.url().includes("/lookup?"));
    await page.goto("/w/acme/catalog/__new-table?volume=main.raw.slow&path=a.csv");
    await lookup;
    await page.getByRole("button", { name: "Choose another file" }).click();
    await page.getByLabel("Volume", { exact: true }).fill("main.raw.orders");
    await page.getByLabel("Or a file already in the volume").fill("x.csv");
    await page.getByRole("button", { name: "Use this file" }).click();
    const alert = page.getByRole("alert");
    await expect(alert).toHaveText("main.raw.orders is not a volume you can use.");
    await letGo();
    await page.waitForTimeout(300);
    await expect(alert).toHaveText("main.raw.orders is not a volume you can use.");
  });

  test("another file gets a table of its own: the name and 'add the rows' of the file before are not kept", async ({
    page,
  }) => {
    await openPage(page, {
      [`GET ${W}/volumes/vol_landing/files/other.csv/versions`]: version("v9"),
      [`GET ${W}/table-loads/op_read_2/preview`]: API[`GET ${W}/table-loads/op_read/preview`],
    });
    await toLoad(page, EMPTY);
    const table = page.getByRole("textbox", { name: "Table" });
    await table.fill("mine");
    await page.getByLabel("Add the rows to an existing table (columns matched by name)").check();
    // Looking at the columns again keeps what was typed.
    await change(page);
    await page.getByRole("button", { name: "Done", exact: true }).click();
    await expect(table).toHaveValue("mine");
    await page.getByRole("button", { name: "Choose another file" }).click();
    await page.getByLabel("Or a file already in the volume").fill("other.csv");
    await page.getByRole("button", { name: "Use this file" }).click();
    await page
      .getByRole("group", { name: /placed_on/ })
      .getByLabel(EMPTY)
      .check();
    await expect(table).toHaveValue("other");
    await expect(page.getByLabel("Create a new table")).toBeChecked();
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

  test("create the table: the page says what the request asks, sent with an Idempotency-Key, and what to do next", async ({
    page,
  }) => {
    const { runs } = await openPage(page);
    await toLoad(page, EMPTY);
    await expect(page.getByRole("textbox", { name: "Catalog" })).toHaveValue("main");
    await expect(page.getByRole("textbox", { name: "Schema" })).toHaveValue("raw");
    await expect(page.getByRole("textbox", { name: "Table" })).toHaveValue("orders");
    const before = facts(page);
    await expect(before).toContainText("incoming/orders.csv");
    await expect(before).toContainText("New table main.raw.orders");
    await expect(before).toContainText("Columns 3 of 3");
    await expect(before).toContainText("Values that do not fit become empty in placed_on.");
    await axe(page);
    await page.getByLabel("Add the rows to an existing table (columns matched by name)").check();
    await expect(before).toContainText("Adds rows to main.raw.orders");
    await page.getByLabel("Create a new table").check();
    await create(page).click();
    const after = page.getByRole("region", { name: "After the load" });
    await expect(after.getByRole("status")).toHaveText("The rows are in main.raw.orders.");
    await expect(after.getByRole("link", { name: "Query the table" })).toHaveAttribute(
      "href",
      "/w/acme/sql?from=main.raw.orders",
    );
    await expect(after.getByRole("link", { name: "Open the table" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/main/raw/orders",
    );
    await expect(after.getByRole("link", { name: "Give access" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/main/raw/orders?tab=grants",
    );
    await expect(create(page)).toHaveCount(0);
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
    await after.getByRole("button", { name: "Load another file" }).click();
    await onSource(page);
    expect(runs).toHaveLength(2);
  });

  type ErrorBody = components["schemas"]["ErrorBody"]["error"];
  const failedWrite = (error: Omit<ErrorBody, "support_id">): Overrides => ({
    [`GET ${W}/operations/op_write`]: {
      json: { ...RUN, id: "op_write", state: "failed", error: { ...error, support_id: "stub-load" } },
    },
  });

  test("a row over the page limit is said under the preview", async ({ page }) => {
    await openPage(page);
    await resultPages(page, (token) => ({
      json:
        token === null
          ? { ...resultPage([["n", "string"]], [["1"]], "p2"), oversized_row: true }
          : resultPage([["n", "string"]], [["2"]]),
    }));
    await readFile(page);
    await expect(page.getByText("Showing 2 of the 2 rows read.")).toBeVisible();
    await expect(page.getByText("At least one of the rows read is larger than 16 MiB.")).toBeVisible();
  });

  test("a load that ended in a state the page does not know: not asked again, and not offered again", async ({
    page,
  }) => {
    const { stubs, runs } = await openPage(page, {
      [`GET ${W}/operations/op_write`]: { json: { ...RUN, id: "op_write", state: "expired", finished_at: NOW } },
    });
    await toLoad(page, EMPTY);
    await create(page).click();
    await expect(page.getByText("It is not known whether the rows reached main.raw.orders.")).toBeVisible();
    await expect(create(page)).toHaveCount(0);
    // Longer than the pause between two reads of an operation.
    await page.waitForTimeout(1_500);
    expect(stubs.sent.filter((s) => s.path.endsWith("/operations/op_write"))).toHaveLength(1);
    expect(runs).toHaveLength(2);
  });

  test("a failed write shows the server's sentence and stays on the page; a retry is a new load", async ({ page }) => {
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
    await create(page).click();
    await expect(page.getByRole("alert")).toHaveText("The value 'soon' cannot be cast to DATE.");
    await expect(page).toHaveURL(/__new-table/);
    await create(page).click();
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
    await create(page).click();
    // The load may have been taken: it is not made another one by an edit, nor after a retry that is refused.
    const heldAsSent = async () => {
      for (const name of ["Catalog", "Schema", "Table"])
        await expect(page.getByRole("textbox", { name, exact: true })).toBeDisabled();
      await expect(page.getByLabel("Create a new table")).toBeDisabled();
      for (const name of ["Choose another file", "Change columns"])
        await expect(page.getByRole("button", { name })).toBeDisabled();
      await expect(page.getByText("It is not known whether the rows reached main.raw.orders.")).toBeVisible();
      await expect(page.getByRole("link", { name: "Open the table" })).toBeVisible();
    };
    const alert = page.getByRole("alert");
    await expect(alert).toBeVisible();
    await heldAsSent();
    await alert.getByRole("button").click();
    await expect(alert).toContainText("Too many requests.");
    await heldAsSent();
    await create(page).click();
    await expect(page.getByText("The rows are in main.raw.orders.")).toBeVisible();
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
      await create(page).click();
      await expect(page.getByText("It is not known whether the rows reached main.raw.orders.")).toBeVisible();
      await page.getByRole("button", { name: "Start over" }).click();
      await onSource(page);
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
    await create(page).click();
    await expect(page.getByRole("alert")).toBeVisible();
    await expect(page.getByRole("textbox", { name: "Table", exact: true })).toBeEnabled();
    await expect(page.getByRole("button", { name: "Start over" })).toHaveCount(0);
  });

  test("a file changed since the preview is not loaded: it is read again and its columns checked", async ({ page }) => {
    const { runs } = await openPage(page, {
      ...failedWrite({ code: "conflict", class: "KRISHIV_FILE_CHANGED", message: "The file changed." }),
      [`GET ${W}/table-loads/op_read_2/preview`]: API[`GET ${W}/table-loads/op_read/preview`],
    });
    await toLoad(page, EMPTY);
    await create(page).click();
    const alert = page.getByRole("alert");
    await expect(alert).toContainText("The file changed after you read it, so nothing was loaded.");
    await expect(create(page)).toBeDisabled();
    await page.route(
      (u) => u.pathname.endsWith("/versions"),
      (route) => route.fulfill(version("v8")),
    );
    await alert.getByRole("button", { name: "Read the file again" }).click();
    await expect.poll(() => runs.length).toBe(3);
    expect(runs[2]?.postDataJSON()).toMatchObject({ mode: "preview", source: { ...SOURCE, version: "v8" } });
    await expect(page.getByRole("group", { name: /placed_on/ })).toBeVisible();
    await expect(create(page)).toBeDisabled();
  });

  test("an outcome nobody knows sends the person to the table, not to a second load", async ({ page }) => {
    const { runs } = await openPage(
      page,
      failedWrite({ code: "unavailable", class: "KRISHIV_LOAD_OUTCOME_UNKNOWN", message: "The outcome is unknown." }),
    );
    await toLoad(page, EMPTY);
    await page.getByLabel("Add the rows to an existing table", { exact: false }).check();
    const add = page.getByRole("button", { name: "Add the rows" });
    await add.click();
    const alert = page.getByRole("alert");
    await expect(alert).toContainText("It is not known whether the rows reached main.raw.orders.");
    await expect(alert.getByRole("link", { name: "Open the table" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/main/raw/orders",
    );
    await expect(add).toHaveCount(0);
    // Neither the other mode nor another case of the name makes it another table.
    await page.getByLabel("Create a new table").check();
    const table = page.getByLabel("Table", { exact: true });
    await table.fill("Orders");
    await expect(alert).toBeVisible();
    await expect(create(page)).toHaveCount(0);
    // Another table is another load; coming back to the first one is not.
    await table.fill("orders_2");
    await expect(alert).toHaveCount(0);
    await expect(create(page)).toBeEnabled();
    await table.fill("orders");
    await expect(create(page)).toHaveCount(0);
    expect(runs).toHaveLength(2);
    // Starting over is the person's own decision.
    await alert.getByRole("button", { name: "Start over" }).click();
    await onSource(page);
    expect(runs).toHaveLength(2);
  });

  test("the table and mode stay as sent while a load runs, so its end is said about them", async ({ page }) => {
    await openPage(
      page,
      failedWrite({ code: "unavailable", class: "KRISHIV_LOAD_OUTCOME_UNKNOWN", message: "The outcome is unknown." }),
    );
    await toLoad(page, EMPTY);
    let over = false;
    await page.route(
      (u) => u.pathname === `${W}/operations/op_write`,
      (route) => (over ? route.fallback() : route.fulfill({ json: { ...RUN, id: "op_write", state: "running" } })),
    );
    await create(page).click();
    for (const name of ["Catalog", "Schema", "Table"])
      await expect(page.getByRole("textbox", { name, exact: true })).toBeDisabled();
    await expect(page.getByLabel("Create a new table")).toBeDisabled();
    over = true;
    await expect(page.getByRole("alert")).toContainText("It is not known whether the rows reached main.raw.orders.");
    await expect(page.getByLabel("Table", { exact: true })).toBeEnabled();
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
    await expect(facts(page)).toContainText("Columns 1 of 2");
    await create(page).click();
    await expect.poll(() => runs.length).toBe(2);
    expect(runs[1]?.postDataJSON()).toMatchObject({ columns: [{ name: "id", type: "bigint", misfit: "fail" }] });
  });

  test("a file the volume holds no version of is not read", async ({ page }) => {
    const { runs } = await openPage(page, { [VERSIONS]: { json: { versions: [] } } });
    await readFile(page);
    await expect(page.getByRole("alert")).toHaveText("The volume holds no version of this file. Upload it again.");
    expect(runs).toHaveLength(0);
  });

  test("upload a file to a volume, then preview it", async ({ page }) => {
    const STORE = "http://store.test:9000";
    await page.route(`${STORE}/**`, async (route) => {
      const cors = {
        "access-control-allow-origin": (await route.request().headerValue("origin")) ?? "*",
        "access-control-allow-methods": "PUT",
        "access-control-allow-headers": "x-amz-checksum-sha256",
        "access-control-expose-headers": "ETag",
      };
      if (route.request().method() === "OPTIONS") return route.fulfill({ status: 204, headers: cors });
      return route.fulfill({ status: 200, headers: { ...cors, etag: '"e1"' } });
    });
    const FILES = `${W}/volumes/vol_landing/files`;
    await page.clock.setFixedTime(new Date(NOW));
    const stubs = await stubApi(page, {
      ...API,
      [`GET ${W}/lookup`]: {
        json: { items: [{ id: "vol_landing", kind: "volume", full_name: "main.raw.landing" }] },
      },
      [`GET ${FILES}/orders.csv/versions`]: version("v1"),
      [`POST ${FILES}:upload`]: {
        status: 201,
        json: {
          handle: "fwh_1",
          file_id: "fil_1",
          expires_at: "2026-12-13T08:00:00Z",
          parts: [{ number: 1, url: `${STORE}/lake/orders.csv?partNumber=1`, headers: [] }],
        },
      },
      [`POST ${FILES}:complete`]: {
        json: { path: "orders.csv", file_id: "fil_1", size: 3, version: "v1", modified_at: NOW },
      },
    });
    await page.route(
      (u) => u.pathname === `${W}/table-loads`,
      (route) => route.fulfill({ status: 202, json: { ...RUN, id: "op_read" } }),
    );
    await page.goto("/w/acme/catalog/__new-table");
    await stubs.settled();
    await page.getByLabel("Volume", { exact: true }).fill("main.raw.landing");
    await page
      .getByLabel("Upload a file", { exact: true })
      .setInputFiles({ name: "orders.csv", mimeType: "text/csv", buffer: Buffer.from("a,b") });
    await change(page);
    await expect(typeOf(page, "placed_on")).toHaveValue("date");
    await expect(page).toHaveURL(/\?volume=main\.raw\.landing&path=orders\.csv$/);
    expect(stubs.sent.filter((s) => s.path === `${FILES}:complete`)).toHaveLength(1);
    // The volume is looked up as a volume: a table of that name is not an answer.
    const kinds = stubs.sent
      .filter((s) => s.path === `${W}/lookup`)
      .map((s) => new URL(s.request.url()).searchParams.get("kind"));
    expect([...new Set(kinds)]).toEqual(["volume"]);
  });

  test("a link to a file outside the volume, or to no volume, shows the source again and reads nothing", async ({
    page,
  }) => {
    const { runs } = await openPage(page);
    await page.goto("/w/acme/catalog/__new-table?volume=main.raw.landing&path=..%2Fother%2Fx.csv");
    await expect(page.getByRole("alert")).toHaveText(
      "Name a file inside the volume: a path cannot have . or .. parts.",
    );
    await expect(page.getByLabel("Or a file already in the volume")).toHaveValue("../other/x.csv");
    await page.getByRole("button", { name: "Use this file" }).click();
    await expect(page.getByRole("alert")).toBeVisible();
    await page.goto("/w/acme/catalog/__new-table?volume=main.raw.orders&path=x.csv");
    await expect(page.getByRole("alert")).toHaveText("main.raw.orders is not a volume you can use.");
    expect(runs).toHaveLength(0);
  });

  test("a name that is not a volume is refused before anything is sent", async ({ page }) => {
    await openPage(page);
    await page.goto("/w/acme/catalog/__new-table");
    await page.getByLabel("Volume", { exact: true }).fill("main.raw.orders");
    await page.getByLabel("Or a file already in the volume").fill("x.csv");
    await page.getByRole("button", { name: "Use this file" }).click();
    await expect(page.getByRole("alert")).toHaveText("main.raw.orders is not a volume you can use.");
  });
});
