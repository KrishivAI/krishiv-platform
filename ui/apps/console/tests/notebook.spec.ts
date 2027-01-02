// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Notebook page: the notebook opens from the relay with an `edit`
// ticket and no cookie; SQL, Python and Markdown cells show; Jupyter's command keys add, change and delete cells;
// an edit is saved within 5 s with the version read as `If-Match`, code only; a stale version stops the saving with
// "Reload"; someone else editing opens it read-only with their name; a SQL cell runs as a statement of its own, shows
// its rows and stores them with a `run` ticket; a stored result shows at the next open, a running one is followed.
// Piece 4: Versions lists the kept versions, opens one read-only and restores it over the head's token.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Locator, type Page, type Route } from "@playwright/test";
import {
  NB_FILE,
  NB_VERSIONS,
  NB_VERSIONS_PATH,
  NOTEBOOK_SESSION,
  NOTEBOOK,
  NOTEBOOK_S9,
  NOW,
  relayNotebook,
  stubApi,
  type Overrides,
} from "./stubs";
import { fitsEverywhere } from "./widths";

type Json = Record<string, unknown>;
const FILE = NB_FILE;

type Relay = {
  reads: { auth: string | undefined; cookie: string | undefined }[];
  puts: { text: string; ifMatch: string | undefined; auth: string | undefined; cookie: string | undefined }[];
  tickets: Json[];
  statements: Json[];
  refuseSave?: Json;
  /** `?version=` reads, list reads and restores, in order; `refuseRestore` answers the next restore with a 409. */
  versionReads: string[];
  lists: number;
  restores: { path: string; body: Json }[];
  refuseRestore?: Json;
};

async function open(
  page: Page,
  opts: {
    ticket?: { status: number; json: Json };
    overrides?: Overrides;
    refuseSave?: Json;
    before?: () => Promise<unknown>;
    /** Another editor saves and leaves between the page's first read and its edit ticket. */
    savedBetween?: boolean;
    /** The notebook does not show until the test answers a held read. */
    held?: boolean;
  } = {},
): Promise<Relay> {
  const relay: Relay = {
    reads: [],
    puts: [],
    tickets: [],
    statements: [],
    refuseSave: opts.refuseSave,
    versionReads: [],
    lists: 0,
    restores: [],
  };
  const stubs = await stubApi(page, opts.overrides);
  let n = 0;
  let token = 1;
  await page.route(
    (url) => url.pathname === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/notebook-tickets",
    async (route: Route) => {
      const b = JSON.parse(route.request().postData() ?? "{}") as Json;
      relay.tickets.push(b);
      if (b.right === "edit" && opts.ticket) return route.fulfill(opts.ticket);
      if (b.right === "edit" && opts.savedBetween) token++;
      return route.fulfill({
        json: { ticket: `nbt-${++n}`, right: b.right, generation: 3, expires_at: "2026-12-13T18:00:00Z" },
      });
    },
  );
  await page.route(
    (url) => url.pathname === `/k/notebooks/${FILE}`,
    async (route: Route) => {
      const req = route.request();
      const headers = await req.allHeaders();
      const version = new URL(req.url()).searchParams.get("version");
      if (req.method() === "GET" && version !== null) {
        relay.versionReads.push(`${version} ${headers["authorization"]}`);
        return route.fulfill({
          json: { ...relayNotebook(version), size: 640, notebook: NOTEBOOK_S9, read_only: true },
        });
      }
      if (req.method() === "GET") {
        relay.reads.push({ auth: headers["authorization"], cookie: headers["cookie"] });
        return route.fulfill({ json: relayNotebook(`v${token}`) });
      }
      relay.puts.push({
        text: req.postData() ?? "",
        ifMatch: headers["if-match"],
        auth: headers["authorization"],
        cookie: headers["cookie"],
      });
      if (relay.refuseSave) return route.fulfill({ status: 409, json: { error: relay.refuseSave } });
      return route.fulfill({ json: { version_token: `v${++token}` } });
    },
  );
  await page.route(
    (url) => url.pathname === NB_VERSIONS_PATH,
    async (route: Route) => {
      relay.lists++;
      return route.fulfill({ json: NB_VERSIONS });
    },
  );
  await page.route(
    (url) => url.pathname.endsWith(":restore"),
    async (route: Route) => {
      const req = route.request();
      relay.restores.push({
        path: new URL(req.url()).pathname,
        body: JSON.parse(req.postData() ?? "{}") as Json,
      });
      const refused = relay.refuseRestore;
      relay.refuseRestore = undefined;
      if (refused) return route.fulfill({ status: 409, json: { error: refused } });
      return route.fulfill({
        json: {
          path: "reports/late devices.ipynb",
          file_id: FILE,
          size: 640,
          version: `v${++token}`,
          modified_at: NOW,
        },
      });
    },
  );
  await page.route(
    (url) => /^\/api\/v1\/w\/ws_01jde6x3rgf8xsrbaebxn7q37a\/statements(\/[^/]+(\/result)?)?$/.test(url.pathname),
    async (route: Route) => {
      const req = route.request();
      const url = new URL(req.url());
      if (req.method() === "POST") {
        relay.statements.push(JSON.parse(req.postData() ?? "{}") as Json);
        return route.fulfill({ json: { id: "st-1", state: "running", compute: "default", submitted_at: NOW } });
      }
      if (url.pathname.endsWith("/result"))
        return route.fulfill({
          json: { columns: [{ name: "device_id", type: "string" }], rows: [["dev-04417"], [null]] },
        });
      return route.fulfill({
        json: {
          id: "st-1",
          state: "succeeded",
          compute: "default",
          submitted_at: NOW,
          elapsed_ms: 1400,
          row_count: 2,
          query_id: "q_7f3a91",
        },
      });
    },
  );
  await opts.before?.();
  await page.goto(`/w/acme/notebooks/${FILE}`);
  if (opts.held) return relay;
  await stubs.settled();
  await expect(page.getByRole("heading", { level: 1, name: "late devices" })).toBeVisible();
  return relay;
}

/** The header's save state (the kernel's state is a status of its own). */
const saveState = (page: Page) => page.locator(".nb-lead").getByRole("status");
const cells = (page: Page) => page.getByRole("list", { name: "Cells" }).locator("> li");
/** The text cell at the top, as it is read. */
const intro = (page: Page) => cells(page).nth(0).locator(".nb-t");
/** Opens the text cell at the top for writing; its editor has the focus. */
async function editIntro(page: Page) {
  await intro(page).dblclick();
  await expect(page.getByRole("textbox", { name: "Cell 1 text" })).toBeFocused();
}
/** Opens the "…" menu of a cell (counted from 0) or of the page, and gives the menu's item. */
async function menuItem(page: Page, of: number | "page", name: string) {
  await page
    .getByRole("button", { name: `More actions: ${of === "page" ? "late devices" : `cell ${of + 1}`}` })
    .click();
  return page.getByRole("menuitem", { name, exact: true });
}

test("the notebook opens from the relay with an edit ticket and never the cookie", async ({ page }) => {
  const relay = await open(page);
  await expect(cells(page)).toHaveCount(3);
  await expect(cells(page).nth(0)).toHaveAccessibleName("Cell 1, Text");
  await expect(cells(page).nth(1)).toHaveAccessibleName("Cell 2, SQL");
  await expect(cells(page).nth(2)).toHaveAccessibleName("Cell 3, Python");
  await expect(page.getByRole("textbox", { name: "Cell 2 text" })).toHaveText(
    "SELECT device_id FROM samples.fleet.devices",
  );
  expect(relay.tickets.slice(0, 2)).toEqual([
    { file_id: FILE, right: "read" },
    { file_id: FILE, right: "edit" },
  ]);
  // Read again once editing is held: another editor may have saved between the two.
  expect(relay.reads).toEqual([
    { auth: "Bearer nbt-1", cookie: undefined },
    { auth: "Bearer nbt-2", cookie: undefined },
  ]);
  await expect(saveState(page)).toHaveText("Saved.");
});

test("an edit is saved within 5 s, code only, with the version read as If-Match", async ({ page }) => {
  const relay = await open(page);
  await editIntro(page);
  await page.keyboard.press("End");
  await page.keyboard.insertText(" this week");
  await expect(saveState(page)).toHaveText("Not saved yet.");
  await expect.poll(() => relay.puts.length, { timeout: 7_000 }).toBe(1);
  await expect(saveState(page)).toHaveText("Saved.");
  const put = relay.puts[0];
  expect(put?.ifMatch).toBe('"v1"');
  expect(put?.auth).toBe("Bearer nbt-2");
  expect(put?.cookie).toBeUndefined();
  const saved = JSON.parse(put?.text ?? "{}") as { nbformat_minor: number; cells: Json[]; metadata: Json };
  expect(saved.nbformat_minor).toBe(5);
  expect(saved.cells[0]).toMatchObject({ id: "intro", source: "# Late devices this week" });
  expect(saved.cells[1]).toMatchObject({
    id: "q1",
    metadata: { krishiv: { language: "sql" } },
    outputs: [],
    execution_count: null,
  });
  expect(saved.metadata).toMatchObject({ krishiv: { format_version: 1 } });
});

test("command keys add, change and delete cells as in Jupyter", async ({ page }) => {
  await open(page);
  const editor = page.getByRole("textbox", { name: "Cell 2 text" });
  await editor.click();
  await page.keyboard.press("Escape");
  await expect(cells(page).nth(1)).toBeFocused();
  await page.keyboard.press("b");
  await expect(cells(page)).toHaveCount(4);
  await expect(cells(page).nth(2)).toHaveAccessibleName("Cell 3, SQL");
  await expect(page.getByRole("textbox", { name: "Cell 3 text" })).toBeFocused();
  await page.keyboard.press("Escape");
  await page.keyboard.press("m");
  await expect(cells(page).nth(2)).toHaveAccessibleName("Cell 3, Text");
  await page.keyboard.press("y");
  await expect(cells(page).nth(2)).toHaveAccessibleName("Cell 3, SQL");
  await page.keyboard.press("a");
  await expect(cells(page)).toHaveCount(5);
  await page.keyboard.press("Escape");
  await page.keyboard.press("d");
  await page.keyboard.press("d");
  await expect(cells(page)).toHaveCount(4);
  await page.keyboard.press("k");
  await expect(cells(page).nth(1)).toBeFocused();
});

test("a SQL cell runs as a statement of its own and shows its rows", async ({ page }) => {
  const relay = await open(page);
  await page.getByRole("textbox", { name: "Cell 2 text" }).click();
  await page.keyboard.press("ControlOrMeta+Enter");
  const out = page.getByRole("region", { name: "Result of cell 2" });
  await expect(out.getByRole("row")).toHaveCount(3);
  await expect(out.getByRole("row").nth(1)).toHaveText("dev-04417");
  await expect(out.getByRole("row").nth(2)).toHaveText("NULL");
  await expect(cells(page).nth(1).getByText("SQL, 1.4 s")).toBeVisible();
  // The query's Profile, on the Query page.
  await expect(await menuItem(page, 1, "Profile")).toHaveAttribute("href", "/w/acme/queries/q_7f3a91");
  expect(relay.statements).toEqual([
    { text: "SELECT device_id FROM samples.fleet.devices", compute: "default", wait_timeout: 0 },
  ]);
});

/** The relay's store of SQL cells' outputs: what the page wrote, and the objects an open reads. */
function outputStore(page: Page, objects: Json[] = []) {
  const writes: { cell: string | null; auth?: string; cookie?: string; match?: string; body: Json }[] = [];
  const store = {
    writes,
    objects,
    route: () =>
      page.route(
        (url) => url.pathname === `/k/notebooks/${FILE}/outputs`,
        async (route: Route) => {
          const req = route.request();
          if (req.method() !== "PUT") return route.fulfill({ json: { cells: store.objects } });
          const h = await req.allHeaders();
          writes.push({
            cell: new URL(req.url()).searchParams.get("cell"),
            auth: h["authorization"],
            cookie: h["cookie"],
            match: h["if-match"] ?? h["if-none-match"],
            body: JSON.parse(req.postData() ?? "{}") as Json,
          });
          return route.fulfill({ json: { object_version: `o${writes.length}` } });
        },
      ),
  };
  return store;
}
const SQL_CELL = { cell_id: "q1", execution: "st-0", state: "done", object_version: "o0", source_hash: "other" };

test("a SQL cell's result is stored with a run ticket, when it starts and when it ends", async ({ page }) => {
  const store = outputStore(page);
  const relay = await open(page, { before: store.route });
  await runCellN(page, 1);
  await expect(cells(page).nth(1).getByText("SQL, 1.4 s")).toBeVisible();
  await expect.poll(() => store.writes.length).toBe(2);
  const [start, end] = store.writes;
  expect(start).toMatchObject({
    cell: "q1",
    match: "*",
    body: { execution: "st-1", state: "running", outputs: [] },
  });
  expect(end).toMatchObject({ match: '"o1"', body: { execution: "st-1", state: "done" } });
  expect(JSON.stringify(end!.body)).toContain("dev-04417");
  expect(relay.tickets.map((t) => t.right)).toEqual(["read", "edit", "run", "run"]);
  expect(relay.tickets.every((t) => !("kernel_id" in t))).toBe(true);
  for (const w of store.writes) expect(w).toMatchObject({ auth: expect.stringMatching(/^Bearer nbt-/) });
  for (const w of store.writes) expect(w.cookie).toBeUndefined();
});

test("a stored SQL result shows at the open, from an earlier version; a running one is followed and stored", async ({
  page,
}) => {
  const table = {
    output_type: "display_data",
    data: {
      "application/vnd.dataresource+json": {
        schema: { fields: [{ name: "n", type: "BIGINT" }] },
        data: [["7"], ["8"]],
      },
    },
    metadata: {},
  };
  const store = outputStore(page, [{ ...SQL_CELL, outputs: [table] }]);
  const relay = await open(page, { before: store.route });
  const out = page.getByRole("region", { name: "Result of cell 2" });
  await expect(out.getByRole("row").nth(1)).toHaveText("7");
  await expect(cells(page).nth(1)).toContainText("Showing the first 2 rows");
  await expect(cells(page).nth(1)).toContainText("earlier version");
  expect(relay.statements).toEqual([]);

  store.objects = [{ ...SQL_CELL, state: "running", outputs: [] }];
  await page.reload();
  await expect(out.getByRole("row").nth(1)).toHaveText("dev-04417");
  await expect.poll(() => store.writes.length).toBe(1);
  expect(store.writes[0]).toMatchObject({ match: '"o0"', body: { execution: "st-0", state: "done" } });
  expect(relay.statements).toEqual([]);
});

/** A stored table of `columns` columns, as the relay gives it. */
function storedTable(columns: number): Json {
  const names = Array.from({ length: columns }, (_, i) => `reading_${i + 1}`);
  return {
    output_type: "display_data",
    data: {
      "application/vnd.dataresource+json": {
        schema: { fields: names.map((name) => ({ name, type: "BIGINT" })) },
        data: [names.map(() => "90071992547409931"), names.map(() => null)],
      },
    },
    metadata: {},
  };
}

test("a SQL cell's output fits every screen size, light and dark", async ({ page }) => {
  test.slow();
  const store = outputStore(page, [{ ...SQL_CELL, outputs: [storedTable(1)] }]);
  await open(page, { before: store.route });
  const out = cells(page).nth(1).locator(".nb-out");
  await expect(out).toContainText("earlier version");
  await expect(out).toContainText("Showing the first 2 rows");
  await fitsEverywhere(page, out);

  // A failure whose message holds a name too long for a phone.
  const evalue = `The table ${"samples.fleet.".repeat(6)}device_readings_by_hour_and_region cannot be found.`;
  store.objects = [
    { ...SQL_CELL, state: "error", outputs: [{ output_type: "error", ename: "X", evalue, traceback: [] }] },
  ];
  await page.reload();
  await expect(out).toContainText("cannot be found");
  await fitsEverywhere(page, out);
});

test("a wide result scrolls in its own box, not the page", async ({ page }) => {
  const store = outputStore(page, [{ ...SQL_CELL, outputs: [storedTable(40)] }]);
  await open(page, { before: store.route });
  const grid = page.getByRole("region", { name: "Result of cell 2" });
  for (const [width, height] of [
    [360, 780],
    [1440, 900],
    [5120, 1440],
  ] as const) {
    await page.setViewportSize({ width, height });
    await expect(grid).toBeVisible();
    const at = await grid.evaluate((el) => ({
      page: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      right: el.getBoundingClientRect().right,
      inside: el.scrollWidth > el.clientWidth,
    }));
    expect(at.page, `${width}`).toBe(0);
    expect(at.right, `${width}`).toBeLessThanOrEqual(width);
    expect(at.inside, `${width}`).toBe(true);
  }
});

test("a SQL cell runs without a notebook session, and says when its result could not be stored", async ({ page }) => {
  const relay = await open(page, { overrides: { [`POST ${SESSIONS}`]: { status: 503, json: {} } } });
  await page.route(
    (url) => url.pathname === `/k/notebooks/${FILE}/outputs`,
    (route) => (route.request().method() === "PUT" ? route.fulfill({ status: 503, json: {} }) : route.fallback()),
  );
  await runCellN(page, 1);
  await expect(page.getByRole("region", { name: "Result of cell 2" }).getByRole("row")).toHaveCount(3);
  await expect(cells(page).nth(1)).toContainText("This result could not be stored.");
  expect(relay.statements).toHaveLength(1);
});

test("a followed run whose result is gone says so, and Clear takes a stored result away", async ({ page }) => {
  const store = outputStore(page, [{ ...SQL_CELL, state: "running", outputs: [] }]);
  await open(page, { before: store.route });
  await page.route(
    (url) => url.pathname.endsWith("/statements/st-0"),
    (route) => route.fulfill({ status: 404, json: { error: { code: "not_found", message: "no such statement" } } }),
  );
  await page.reload();
  const sql = cells(page).nth(1);
  await expect(sql).toContainText("This run's result was not kept. Run the cell again to see it.");
  expect(store.writes.every((w) => w.body.execution === "st-0")).toBe(true);

  const cleared: (string | null)[] = [];
  await page.route(
    (url) => url.pathname === `/k/notebooks/${FILE}/outputs`,
    (route) => {
      if (route.request().method() !== "DELETE") return route.fallback();
      cleared.push(new URL(route.request().url()).searchParams.get("cell"));
      return route.fulfill({ status: 204 });
    },
  );
  await (await menuItem(page, 1, "Clear this cell's output")).click();
  await expect(sql).not.toContainText("was not kept");
  expect(cleared).toEqual(["q1"]);
});

test("a setting says it lasts for its cell only", async ({ page }) => {
  await open(page);
  const sql = cells(page).nth(1);
  await sql.getByRole("textbox").click();
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.insertText("USE samples.fleet");
  await runCellN(page, 1);
  await expect(sql).toContainText("Settings, USE and temporary views last for this cell only.");
});

test("a notebook session the server ended is opened again without a word", async ({ page }) => {
  const relay = await open(page, {
    refuseSave: { code: "KRISHIV_NOTEBOOK_CHANGED", class: "conflict", message: "changed" },
    overrides: {
      [`GET ${SESSIONS}/nbs_1`]: {
        status: 410,
        json: { error: { code: "gone", class: "KRISHIV_NOTEBOOK_SESSION_RESTARTED", message: "restarted" } },
      },
    },
  });
  await editIntro(page);
  await page.keyboard.insertText("x");
  await expect(page.getByRole("alert")).toContainText("This notebook changed", { timeout: 7_000 });
  relay.refuseSave = undefined;
  const opened = page.waitForRequest((r) => r.method() === "POST" && new URL(r.url()).pathname === SESSIONS);
  await page.getByRole("button", { name: "Reload" }).click();
  await opened;
  await expect(page.getByRole("alert")).toHaveCount(0);
});

test("a stale version stops the saving until Reload", async ({ page }) => {
  const relay = await open(page, {
    refuseSave: { code: "KRISHIV_NOTEBOOK_CHANGED", class: "conflict", message: "changed" },
  });
  await editIntro(page);
  await page.keyboard.insertText("x");
  await expect(page.getByRole("alert")).toContainText("This notebook changed since you opened it", { timeout: 7_000 });
  relay.refuseSave = undefined;
  await page.getByRole("button", { name: "Reload" }).click();
  await expect(page.getByRole("alert")).toHaveCount(0);
  expect(relay.reads).toHaveLength(4);
  await expect(intro(page)).toHaveText("Late devices");
});

test("a save by another editor between the read and the edit ticket is what gets edited", async ({ page }) => {
  const relay = await open(page, { savedBetween: true });
  await editIntro(page);
  await page.keyboard.insertText("x");
  await expect.poll(() => relay.puts.length, { timeout: 7_000 }).toBe(1);
  expect(relay.puts[0]?.ifMatch).toBe('"v2"');
});

test("leaving while the notebook is read asks for no edit ticket", async ({ page }) => {
  const relay = await open(page, {
    refuseSave: { code: "KRISHIV_NOTEBOOK_CHANGED", class: "conflict", message: "changed" },
  });
  await editIntro(page);
  await page.keyboard.insertText("x");
  await expect(page.getByRole("alert")).toContainText("This notebook changed since you opened it", { timeout: 7_000 });
  let answer = (): void => {};
  const held = new Promise<void>((done) => (answer = done));
  let asked = false;
  await page.route(
    (url) => url.pathname === `/k/notebooks/${FILE}`,
    async (route: Route) => {
      asked = true;
      await held;
      await route.fallback();
    },
  );
  await page.getByRole("button", { name: "Reload" }).click();
  await expect.poll(() => asked).toBe(true);
  await page.getByRole("link", { name: "Home" }).first().click();
  await expect(page.getByRole("heading", { level: 1, name: "late devices" })).toHaveCount(0);
  const before = relay.tickets.length;
  answer();
  await expect.poll(() => relay.reads.length).toBe(3);
  await page.waitForTimeout(500);
  expect(relay.tickets).toHaveLength(before);
});

test("leaving saves the edit and gives no hold back: another tab of the person may be saving under it", async ({
  page,
}) => {
  const relay = await open(page);
  const released: string[] = [];
  page.on("request", (r) => {
    if (r.method() === "DELETE" && r.url().includes("/notebook-presence/")) released.push(r.url());
  });
  await editIntro(page);
  await page.keyboard.press("End");
  await page.keyboard.insertText("x");
  await page.getByRole("link", { name: "Home" }).first().click();
  await expect.poll(() => relay.puts.length).toBe(1);
  expect(relay.puts[0]?.text).toContain("# Late devicesx");
  await page.waitForTimeout(500);
  expect(released).toEqual([]);
});

const BEING_EDITED = { code: "KRISHIV_NOTEBOOK_BEING_EDITED", class: "conflict", message: "being edited" };

test("a save refused for a released hold asks for editing again and writes", async ({ page }) => {
  const relay = await open(page, { refuseSave: BEING_EDITED });
  // Refused until the page asks to edit again: a ticket to read or to run does not give the hold back.
  page.on("request", (r) => {
    if (r.method() !== "POST" || !r.url().endsWith("/notebook-tickets") || relay.puts.length === 0) return;
    if ((r.postDataJSON() as { right?: string }).right === "edit") relay.refuseSave = undefined;
  });
  await editIntro(page);
  await page.keyboard.insertText("x");
  await expect(saveState(page)).toHaveText("Saved.", { timeout: 7_000 });
  expect(relay.puts).toHaveLength(2);
  expect(relay.puts[1]?.ifMatch).toBe(relay.puts[0]?.ifMatch);
  expect(relay.puts[1]?.auth).not.toBe(relay.puts[0]?.auth);
});

test("a page that Back shows again takes no edits until it has read the notebook", async ({ page }) => {
  await open(page);
  const editor = page.getByRole("textbox", { name: "Cell 2 text" });
  await expect(editor).toHaveText(/SELECT device_id FROM samples\.fleet\.devices/);
  let answer = (): void => {};
  const held = new Promise<void>((done) => (answer = done));
  await page.route(
    (url) => url.pathname === `/k/notebooks/${FILE}`,
    async (route: Route) => {
      await held;
      await route.fallback();
    },
  );
  await page.evaluate(() => {
    dispatchEvent(new PageTransitionEvent("pagehide", { persisted: true }));
    dispatchEvent(new PageTransitionEvent("pageshow", { persisted: true }));
  });
  await editor.click();
  await page.keyboard.insertText("zzz");
  await expect(editor).not.toContainText("zzz");
  answer();
  await editor.click();
  await page.keyboard.insertText("zzz");
  await expect(editor).toContainText("zzz");
});

test("someone else editing opens it read-only with their name", async ({ page }) => {
  const relay = await open(page, {
    ticket: {
      status: 409,
      json: {
        error: {
          code: "KRISHIV_NOTEBOOK_BEING_EDITED",
          class: "conflict",
          message: "being edited",
          details: { holder: { id: "usr_bea", name: "Bea Lindqvist" } },
        },
      },
    },
  });
  await expect(page.getByRole("note")).toHaveText(
    "Bea Lindqvist is editing: you can read this notebook and run its cells.",
  );
  expect(relay.tickets.map((t) => t.right)).toEqual(["read", "edit"]);
  await expect(page.getByRole("button", { name: "SQL", exact: true })).toHaveCount(0);
  await intro(page).dblclick();
  await expect(page.getByRole("textbox", { name: "Cell 1 text" })).toHaveCount(0);
  const editor = page.getByRole("textbox", { name: "Cell 2 text" });
  await editor.click();
  await page.keyboard.insertText("x");
  await expect(editor).toHaveText("SELECT device_id FROM samples.fleet.devices");
  await page.keyboard.press("Escape");
  await page.keyboard.press("b");
  await expect(cells(page)).toHaveCount(3);
});

test("a missing notebook says so", async ({ page }) => {
  await stubApi(page);
  await page.route(
    (url) => url.pathname === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/notebook-tickets",
    (route) =>
      route.fulfill({ status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", class: "not_found", message: "no" } } }),
  );
  await page.goto(`/w/acme/notebooks/${FILE}`);
  await expect(page.getByRole("heading", { level: 1, name: "Notebook not found" })).toBeVisible();
  await expect(page.getByRole("link", { name: "Go to the start page" })).toHaveAttribute("href", "/");
});

/** The panel and the old version are not addresses of their own, so U6's axe pass cannot reach them: checked here. */
async function axeProblems(page: Page): Promise<string[]> {
  const axe = await new AxeBuilder({ page })
    .withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"])
    .analyze();
  return axe.violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join(", ")}`);
}

async function openVersions(page: Page) {
  await (await menuItem(page, "page", "Versions")).click();
  return page.getByRole("complementary", { name: "Versions" }).locator(".nb-versions > li");
}

test("Versions lists the kept versions, opens one read-only and restores it over the head's token", async ({
  page,
}) => {
  const relay = await open(page);
  // An edit not saved yet is written before the restore, so the restore names the head it made.
  await editIntro(page);
  await page.keyboard.press("End");
  await page.keyboard.insertText(" this week");
  const rows = await openVersions(page);
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(0)).toContainText("Now");
  await expect(rows.nth(0)).toContainText("Asha Rao");
  await expect(rows.nth(1)).toContainText("Bea Lindqvist");
  await expect(rows.nth(2)).toContainText("Outside the platform");
  expect(relay.lists).toBe(1);
  expect(await axeProblems(page)).toEqual([]);

  await rows.nth(1).getByRole("button").click();
  const banner = page.getByRole("region", { name: /^Version of .* by Bea Lindqvist$/ });
  await expect(banner).toBeVisible();
  await expect(page.getByRole("heading", { name: /by Bea Lindqvist$/ })).toBeFocused();
  expect(relay.versionReads).toEqual(["s9 Bearer nbt-2"]);
  await expect(cells(page)).toHaveCount(2);
  await expect(intro(page)).toHaveText("Late devices (draft)");
  const old = page.getByRole("textbox", { name: "Cell 2 text" });
  await old.click();
  await page.keyboard.insertText("x");
  await expect(old).toHaveText("SELECT * FROM samples.fleet.devices");
  // The page's own actions and cells wait behind the old version.
  await expect(page.getByRole("button", { name: "Run all" })).toHaveCount(0);
  await expect(page.getByRole("group", { name: "Add a cell" })).toHaveCount(0);
  expect(await axeProblems(page)).toEqual([]);

  await banner.getByRole("button", { name: "Restore this version" }).click();
  await expect(page.getByRole("status").filter({ hasText: /^Restored the version of / })).toBeVisible();
  expect(relay.puts.map((p) => p.ifMatch)).toEqual(['"v1"']);
  expect(relay.restores).toEqual([
    {
      path: "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/volumes/vol_notebooks/files/reports%2Flate%20devices.ipynb:restore",
      body: { version: "s9", if_version: "v2" },
    },
  ]);
  // The new head is read again; the banner is gone.
  expect(relay.reads).toHaveLength(4);
  await expect(banner).toHaveCount(0);
  await expect(cells(page)).toHaveCount(3);
});

test("a restore over a moved head offers Reload; a version no longer kept says so", async ({ page }) => {
  const relay = await open(page);
  const rows = await openVersions(page);
  await rows.nth(1).getByRole("button").click();
  const restore = page.getByRole("button", { name: "Restore this version" });

  relay.refuseRestore = { code: "conflict", class: "KRISHIV_FILE_CHANGED", message: "changed" };
  await restore.click();
  const note = page.getByRole("status").filter({ hasText: "The notebook changed since you opened it" });
  await expect(note).toBeVisible();
  // Still on the old version: nothing was restored.
  await expect(intro(page)).toHaveText("Late devices (draft)");

  relay.refuseRestore = { code: "conflict", class: "KRISHIV_FILE_VERSION_GONE", message: "gone" };
  await restore.click();
  await expect(page.getByRole("status").filter({ hasText: "This version is no longer kept." })).toBeVisible();
  await expect.poll(() => relay.lists).toBe(2);

  await page.getByRole("button", { name: "Back to current" }).click();
  await expect(cells(page)).toHaveCount(3);
  await expect(intro(page)).toHaveText("Late devices");
  expect(relay.restores.map((r) => r.body)).toEqual([
    { version: "s9", if_version: "v1" },
    { version: "s9", if_version: "v1" },
  ]);
});

test("a person who only reads can open a version but not restore it", async ({ page }) => {
  await open(page, {
    ticket: {
      status: 403,
      json: { error: { code: "permission_denied", class: "permission_denied", message: "no" } },
    },
  });
  const rows = await openVersions(page);
  await rows.nth(1).getByRole("button").click();
  await expect(page.getByRole("heading", { name: /by Bea Lindqvist$/ })).toBeVisible();
  await expect(page.getByRole("button", { name: "Restore this version" })).toHaveCount(0);
});

const SESSIONS = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/notebook-sessions";
const runCellN = (page: Page, i: number) => cells(page).nth(i).getByRole("button", { name: "Run this cell" }).click();

test("Run all runs each cell after the one above it ended, and stops at the first that fails", async ({ page }) => {
  await open(page);
  // A second SQL cell under the first, then a Python cell; the statements end when the test says.
  const texts: string[] = [];
  const states = ["running", "running"];
  await page.route(
    (url) => /\/statements(\/[^/]+(\/result)?)?$/.test(url.pathname),
    async (route: Route) => {
      const path = new URL(route.request().url()).pathname;
      if (route.request().method() === "POST") {
        texts.push((JSON.parse(route.request().postData() ?? "{}") as { text: string }).text);
        const id = `run-${texts.length - 1}`;
        return route.fulfill({ json: { id, state: "running", compute: "default", submitted_at: NOW } });
      }
      if (path.endsWith("/result")) return route.fulfill({ json: { columns: [], rows: [] } });
      const i = Number(path.slice(-1));
      return route.fulfill({
        json: { id: `run-${i}`, state: states[i], compute: "default", submitted_at: NOW, elapsed_ms: 1, row_count: 0 },
      });
    },
  );
  let kernels = 0;
  await page.route(
    (url) => url.pathname === "/k/sessions/nbs_1/kernels",
    (route: Route) => {
      kernels++;
      return route.fulfill({ status: 503, json: {} });
    },
  );
  await page.getByRole("textbox", { name: "Cell 2 text" }).click();
  await page.keyboard.press("Escape");
  await page.keyboard.press("b");
  await page.keyboard.insertText("SELECT 2");
  await expect(cells(page)).toHaveCount(4);

  const all = page.getByRole("button", { name: "Run all" });
  await all.click();
  await expect.poll(() => texts.length).toBe(1);
  await expect(page.getByRole("button", { name: "Stop", exact: true })).toBeVisible();
  await expect(all).toHaveCount(0);
  await page.waitForTimeout(1_500);
  expect(texts).toEqual(["SELECT device_id FROM samples.fleet.devices"]);
  states[0] = "succeeded";
  await expect.poll(() => texts).toEqual(["SELECT device_id FROM samples.fleet.devices", "SELECT 2"]);
  states[1] = "failed";
  await expect(all).toBeEnabled();
  expect(kernels).toBe(0); // the Python cell under the failed one did not start
});

test("a restore waits for edits that could not be saved", async ({ page }) => {
  const relay = await open(page);
  let away = true;
  await page.route(
    (url) => url.pathname === `/k/notebooks/${FILE}`,
    (route: Route) =>
      away && route.request().method() === "PUT" ? route.fulfill({ status: 503, json: {} }) : route.fallback(),
  );
  await editIntro(page);
  await page.keyboard.press("End");
  await page.keyboard.insertText(" kept");
  const rows = await openVersions(page);
  await rows.nth(1).getByRole("button").click();
  const restore = page.getByRole("button", { name: "Restore this version" });
  await restore.click();
  await expect(page.getByText("Your last edits are not saved yet, so the version was not restored.")).toBeVisible();
  expect(relay.restores).toEqual([]);
  away = false;
  await restore.click();
  await expect(page.getByRole("status").filter({ hasText: /^Restored the version of / })).toBeVisible();
  expect(relay.puts.at(-1)?.text).toContain("# Late devices kept");
});

test("a refused move to another compute says so, and cells run where the session is", async ({ page }) => {
  const relay = await open(page);
  let refuse = true;
  const moves: unknown[] = [];
  await page.route(
    (url) => url.pathname === `${SESSIONS}/nbs_1`,
    async (route: Route) => {
      if (route.request().method() !== "PATCH") return route.fallback();
      moves.push(JSON.parse(route.request().postData() ?? "{}"));
      if (refuse) return route.fulfill({ status: 503, json: {} });
      return route.fulfill({ json: { ...NOTEBOOK_SESSION, compute: "etl-m" } });
    },
  );
  await page
    .locator(".nb-on")
    .getByRole("button", { name: /default/ })
    .click();
  await page.getByRole("menuitemradio", { name: /etl-m/ }).click();
  const alert = page.getByRole("alert").filter({ hasText: "The notebook could not move to etl-m" });
  await expect(alert).toContainText("It still runs on default.");
  await runCellN(page, 1);
  await expect.poll(() => relay.statements.length).toBe(1);
  expect(relay.statements[0]).toMatchObject({ compute: "default" });
  await expect(cells(page).nth(1).getByText("SQL, 1.4 s")).toBeVisible();

  refuse = false;
  await alert.getByRole("button", { name: "Try again" }).click();
  await expect(alert).toHaveCount(0);
  await expect.poll(() => moves).toEqual([{ compute: "etl-m" }, { compute: "etl-m" }]);
  await runCellN(page, 1);
  await expect.poll(() => relay.statements.length).toBe(2);
  expect(relay.statements[1]).toMatchObject({ compute: "etl-m" });
});

test("closing the tab with unsaved edits asks first; with none it does not", async ({ page }) => {
  await open(page);
  const asked: string[] = [];
  page.on("dialog", (d) => {
    asked.push(d.type());
    void d.dismiss();
  });
  await editIntro(page);
  await page.keyboard.insertText("x");
  await page.close({ runBeforeUnload: true });
  await expect.poll(() => asked).toEqual(["beforeunload"]);
  // Staying, the save that began goes on.
  await expect(saveState(page)).toHaveText("Saved.");
  const closed = page.waitForEvent("close");
  await page.close({ runBeforeUnload: true });
  await closed;
  expect(asked).toHaveLength(1);
});

test("signing out with unsaved edits asks once, and then nothing holds the page", async ({ page }) => {
  await open(page);
  // The save that begins does not end, so the edits are unsaved until the page is left.
  await page.route(
    (url) => url.pathname === `/k/notebooks/${FILE}`,
    (route: Route) => (route.request().method() === "PUT" ? undefined : route.fallback()),
  );
  const asked: string[] = [];
  page.on("dialog", (d) => {
    asked.push(d.type());
    // The browser's own question is answered with Stay.
    void (d.type() === "confirm" ? d.accept() : d.dismiss());
  });
  await editIntro(page);
  await page.keyboard.insertText("x");
  await page.getByRole("button", { name: /^Signed in as Asha Rao/ }).click();
  await page.getByRole("menuitem", { name: "Sign out", exact: true }).click();
  await expect(page).toHaveURL(/\/login$/);
  expect(asked).toEqual(["confirm"]);
});

test("a link from one notebook to another opens the other, and saves neither over the other", async ({ page }) => {
  const relay = await open(page);
  const other = "fil_other";
  const puts: string[] = [];
  await page.route(
    (url) => url.pathname === `/k/notebooks/${other}`,
    (route: Route) => {
      if (route.request().method() !== "GET") puts.push(route.request().postData() ?? "");
      return route.fulfill({ json: { ...relayNotebook("o1"), file_id: other, path: "reports/other.ipynb" } });
    },
  );
  await editIntro(page);
  await page.keyboard.press("End");
  await page.keyboard.insertText(" mine");
  await page.evaluate((href) => {
    const a = document.createElement("a");
    a.href = href;
    document.querySelector("main")?.append(a);
    a.click();
  }, `/w/acme/notebooks/${other}`);
  await expect(page.getByRole("heading", { level: 1, name: "other" })).toBeVisible();
  await expect(intro(page)).toHaveText("Late devices");
  await expect.poll(() => relay.puts.length).toBe(1);
  expect(relay.puts[0]?.text).toContain("# Late devices mine");
  expect(puts).toEqual([]);
});

test("Stop ends the cell that runs, and the cells under it do not start", async ({ page }) => {
  await open(page);
  let state = "running";
  const asked: string[] = [];
  await page.route(
    (url) => /\/statements(\/[^/]+)?$/.test(url.pathname),
    async (route: Route) => {
      const path = new URL(route.request().url()).pathname;
      if (route.request().method() === "POST") {
        asked.push(path.slice(path.lastIndexOf("/") + 1));
        if (path.endsWith(":cancel")) state = "cancelled";
      }
      return route.fulfill({ json: { id: "run-0", state, compute: "default", submitted_at: NOW } });
    },
  );
  await page.getByRole("button", { name: "Run all" }).click();
  const stop = page.getByRole("button", { name: "Stop", exact: true });
  await expect(stop).toBeFocused();
  await expect(
    cells(page)
      .nth(1)
      .getByText(/^SQL, running/),
  ).toBeVisible();
  await stop.click();
  await expect(cells(page).nth(1).getByText("SQL, stopped")).toBeVisible();
  await expect(page.getByRole("button", { name: "Run all" })).toBeEnabled();
  expect(asked).toEqual(["statements", "run-0:cancel"]);
  await expect(cells(page).nth(2).getByText("Python", { exact: true })).toBeVisible();
});

test("Stop before a followed run has said its state cancels it, once", async ({ page }) => {
  const store = outputStore(page, [{ ...SQL_CELL, state: "running", outputs: [] }]);
  const asked: string[] = [];
  let answer = () => {};
  const held = new Promise<void>((resolve) => (answer = resolve));
  await open(page, {
    before: async () => {
      await store.route();
      await page.route(
        (url) => /\/statements\/[^/]+$/.test(url.pathname),
        async (route: Route) => {
          const path = new URL(route.request().url()).pathname;
          if (route.request().method() === "POST") asked.push(path.slice(path.lastIndexOf("/") + 1));
          else await held;
          return route.fulfill({
            json: { id: "st-0", state: "cancelled", compute: "default", submitted_at: NOW },
          });
        },
      );
    },
  });
  await page.getByRole("button", { name: "Stop", exact: true }).click();
  await expect.poll(() => asked).toEqual(["st-0:cancel"]);
  answer();
  await expect(cells(page).nth(1).getByText("SQL, stopped")).toBeVisible();
  expect(asked).toEqual(["st-0:cancel"]);
});

test("the folder's link holds a volume whose name has a dot", async ({ page }) => {
  await open(page, {
    before: () =>
      page.route(
        (url) => url.pathname === `/k/notebooks/${FILE}`,
        (route: Route) => route.fulfill({ json: { ...relayNotebook("v1"), volume: "lake.`raw.data`.files" } }),
      ),
  });
  await page.getByRole("button", { name: "More actions: late devices" }).click();
  await expect(page.locator('a[href*="/files/lake/raw.data/files"]').first()).toBeAttached();
});

test("a text cell is read as text, opened with Enter or its menu, and read again when it is left", async ({ page }) => {
  await open(page);
  await expect(intro(page).getByRole("heading", { name: "Late devices" })).toBeVisible();
  const editor = page.getByRole("textbox", { name: "Cell 1 text" });
  await cells(page).nth(0).focus();
  await page.keyboard.press("Enter");
  await expect(editor).toBeFocused();
  await expect(editor).toHaveText("# Late devices");
  await page.keyboard.press("End");
  await page.keyboard.insertText(" today");
  await page.keyboard.press("Escape");
  await expect(cells(page).nth(0)).toBeFocused();
  await expect(intro(page).getByRole("heading", { name: "Late devices today" })).toBeVisible();

  await (await menuItem(page, 0, "Edit text")).click();
  await expect(editor).toBeFocused();
  await page.getByRole("textbox", { name: "Cell 2 text" }).click();
  await expect(editor).toHaveCount(0);

  await page.getByRole("group", { name: "Add a cell" }).getByRole("button", { name: "Text" }).click();
  await expect(cells(page)).toHaveCount(4);
  await expect(page.getByRole("textbox", { name: "Cell 3 text" })).toBeFocused();
});

test("a result shown as a chart is saved as one with the cell, and goes back to a table", async ({ page }) => {
  const store = outputStore(page, [{ ...SQL_CELL, outputs: [storedTable(2)] }]);
  const relay = await open(page, { before: store.route });
  await expect(page.getByRole("region", { name: "Result of cell 2" }).getByRole("row")).toHaveCount(3);
  await (await menuItem(page, 1, "Show as a chart")).click();
  await expect(cells(page).nth(1).getByRole("row")).toHaveCount(0);
  await expect(cells(page).nth(1).locator(".nb-out svg").first()).toBeVisible();
  // On a phone the chart comes first, and its two choices share one row under it.
  await page.setViewportSize({ width: 390, height: 844 });
  const top = async (l: Locator) => (await l.boundingBox())?.y ?? Number.NaN;
  const choice = (name: string) => cells(page).nth(1).getByRole("combobox", { name });
  await expect.poll(async () => (await top(choice("Across"))) === (await top(choice("Up")))).toBe(true);
  expect(await top(cells(page).nth(1).locator(".nb-out svg").first())).toBeLessThan(await top(choice("Across")));
  await page.setViewportSize({ width: 1280, height: 720 });
  await expect.poll(() => relay.puts.length, { timeout: 7_000 }).toBe(1);
  const chart = () =>
    (JSON.parse(relay.puts.at(-1)?.text ?? "{}") as { cells: { metadata: { krishiv?: Json } }[] }).cells[1]?.metadata
      .krishiv;
  expect(chart()).toMatchObject({ language: "sql", chart: expect.anything() });
  await (await menuItem(page, 1, "Show as a table")).click();
  await expect(cells(page).nth(1).getByRole("row")).toHaveCount(3);
  await expect.poll(() => relay.puts.length, { timeout: 7_000 }).toBe(2);
  expect(chart()).toEqual({ language: "sql" });
});

test("on a phone Versions open over the page and close with the version that is opened", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page);
  await (await menuItem(page, "page", "Versions")).click();
  const drawer = page.getByRole("dialog", { name: "Versions" });
  await expect(drawer.locator(".nb-versions > li")).toHaveCount(3);
  expect(await axeProblems(page)).toEqual([]);
  await drawer.locator(".nb-versions > li").nth(1).getByRole("button").click();
  await expect(drawer).toHaveCount(0);
  await expect(page.getByRole("heading", { name: /by Bea Lindqvist$/ })).toBeFocused();
});

test("the list beside a notebook names the open one, also when it lies in a folder", async ({ page }) => {
  await open(page);
  const list = page.getByRole("region", { name: "Queries and notebooks" });
  await expect(list.getByRole("link", { name: "late devices" })).toHaveAttribute("aria-current", "page");
  await expect(list.getByText("No saved queries yet.")).toHaveCount(0);
});

/** A notebook whose SQL cell failed in its last run, with enough notes above it to fill a phone's first screen. */
async function withFailure(page: Page, hold?: Promise<void>) {
  const failed = { output_type: "error", ename: "DIVIDE_BY_ZERO", evalue: "Division by zero.", traceback: [] };
  const store = outputStore(page, [{ ...SQL_CELL, outputs: [failed] }]);
  return open(page, {
    before: async () => {
      await store.route();
      const notes = Array.from({ length: 12 }, (_, i) => ({
        cell_type: "markdown",
        id: `note${i}`,
        metadata: {},
        source: `Note ${i}\n\nMore words.`,
      }));
      await page.route(
        (url) => url.pathname === `/k/notebooks/${FILE}`,
        (route: Route) => {
          const nb = relayNotebook("v1");
          return route.fulfill({ json: { ...nb, notebook: { ...NOTEBOOK, cells: [...notes, ...NOTEBOOK.cells] } } });
        },
      );
      if (hold)
        await page.route(
          (url) => url.pathname === `/k/notebooks/${FILE}/outputs`,
          async (route: Route) => {
            await hold;
            return route.fallback();
          },
        );
    },
  });
}

test("on a phone a notebook opens at the cell whose last run failed", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await withFailure(page);
  const cell = cells(page).nth(13);
  await expect(cell).toContainText("Division by zero");
  await expect(cell).toBeInViewport({ ratio: 1 });
  await expect(cell).toHaveAttribute("aria-current", "true");
  const clear = (part: Locator) => async () => {
    const box = await part.boundingBox();
    const bar = await page.locator(".actions--bar").boundingBox();
    return !!box && !!bar && box.y >= 56 && box.y + box.height <= bar.y;
  };
  // Its hint comes later and makes it higher: the whole cell stays clear of the buttons.
  await expect(cell.locator(".k-error .muted")).toBeVisible();
  await expect.poll(clear(cell)).toBe(true);
  // Where the cell and its error do not fit together, the error is what shows.
  await page.setViewportSize({ width: 390, height: 440 });
  await page.reload();
  await expect(cell.locator(".k-error .muted")).toBeVisible();
  await expect.poll(clear(cell.locator(".k-error"))).toBe(true);
});

test("a notebook does not move to its failed cell once the person uses it, nor on a wide screen", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  let free = () => {};
  const held = new Promise<void>((done) => (free = done));
  const opening = withFailure(page, held);
  await expect(cells(page).nth(0)).toBeVisible();
  await cells(page).nth(0).click();
  free();
  await opening;
  await expect(cells(page).nth(13)).toContainText("Division by zero");
  await expect(cells(page).nth(0)).toBeInViewport();
  await expect(cells(page).nth(0)).toHaveAttribute("aria-current", "true");

  await page.setViewportSize({ width: 1440, height: 500 });
  await page.reload();
  await expect(cells(page).nth(13)).toContainText("Division by zero");
  await expect(cells(page).nth(0)).toHaveAttribute("aria-current", "true");
});

test("a failed SQL cell has the reason as its title, then the line and the names that may be meant", async ({
  page,
}) => {
  await open(page);
  await page.route(
    (url) => /\/statements(\/[^/]+)?$/.test(url.pathname),
    (route: Route) =>
      route.fulfill({
        json: {
          id: "run-0",
          state: "failed",
          compute: "default",
          submitted_at: NOW,
          error: {
            class: "UNRESOLVED_COLUMN.WITH_SUGGESTION",
            sqlstate: "42703",
            message:
              "[UNRESOLVED_COLUMN.WITH_SUGGESTION] A column, variable, or function parameter with name `device` cannot be resolved. Did you mean one of the following? [`device_id`, `seen_at`, `gap_hours`]. SQLSTATE: 42703",
            position: { start: 7, stop: 12 },
          },
        },
      }),
  );
  await cells(page).nth(1).getByRole("button", { name: "Run this cell" }).click();
  const alert = cells(page).nth(1).getByRole("alert");
  await expect(alert.getByRole("heading")).toHaveText(
    "A column, variable, or function parameter with name `device` cannot be resolved",
  );
  await expect(alert.getByRole("paragraph")).toHaveText("Line 1. Did you mean device_id, seen_at, or gap_hours?");
  await fitsEverywhere(page, alert);
  await alert.getByText("Details for support").click();
  await expect(alert.getByText("Error class UNRESOLVED_COLUMN.WITH_SUGGESTION, SQLSTATE 42703")).toBeVisible();
});

test("the menu leads to the folder the notebook is in", async ({ page }) => {
  await open(page);
  await expect(await menuItem(page, "page", "Open its folder")).toHaveAttribute(
    "href",
    "/w/acme/files/me/files?prefix=reports%2F",
  );
});
