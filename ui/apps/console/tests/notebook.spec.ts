// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Notebook page: the notebook opens from the relay with an `edit`
// ticket and no cookie; SQL, Python and Markdown cells show; Jupyter's command keys add, change and delete cells;
// an edit is saved within 5 s with the version read as `If-Match`, code only; a stale version stops the saving with
// "Reload"; someone else editing opens it read-only with their name; a SQL cell runs as a statement of its own, shows
// its rows and stores them with a `run` ticket; a stored result shows at the next open, a running one is followed.
// Piece 4: Versions lists the kept versions, opens one read-only and restores it over the head's token.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page, type Route } from "@playwright/test";
import {
  NB_FILE,
  NB_VERSIONS,
  NB_VERSIONS_PATH,
  NOTEBOOK_SESSION,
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
const saveState = (page: Page) => page.locator(".k-page-head").getByRole("status");
const cells = (page: Page) => page.getByRole("list", { name: "Cells" }).getByRole("listitem");

test("the notebook opens from the relay with an edit ticket and never the cookie", async ({ page }) => {
  const relay = await open(page);
  await expect(page.getByText("reports/late devices.ipynb in me.files")).toBeVisible();
  await expect(cells(page)).toHaveCount(3);
  await expect(cells(page).nth(0)).toHaveAccessibleName("Cell 1, Markdown");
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
  await expect(saveState(page)).toHaveText("Saved");
});

test("an edit is saved within 5 s, code only, with the version read as If-Match", async ({ page }) => {
  const relay = await open(page);
  await page.getByRole("textbox", { name: "Cell 1 text" }).click();
  await page.keyboard.press("End");
  await page.keyboard.insertText(" this week");
  await expect(saveState(page)).toHaveText("Not saved yet");
  await expect.poll(() => relay.puts.length, { timeout: 7_000 }).toBe(1);
  await expect(saveState(page)).toHaveText("Saved");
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
  await expect(cells(page).nth(2)).toHaveAccessibleName("Cell 3, Markdown");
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
  await expect(page.getByText("Done in 1.4 s")).toBeVisible();
  await expect(cells(page).nth(1).getByText("[1]")).toBeVisible();
  // The query's Profile, on the Query page.
  await expect(out.locator("..").getByRole("link", { name: "Profile" })).toHaveAttribute(
    "href",
    "/w/acme/queries/q_7f3a91",
  );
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
  await expect(page.getByText("Done in 1.4 s")).toBeVisible();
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
  await sql.getByRole("button", { name: "Clear this cell's output" }).click();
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
  await page.getByRole("textbox", { name: "Cell 1 text" }).click();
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
  await page.getByRole("textbox", { name: "Cell 1 text" }).click();
  await page.keyboard.insertText("x");
  await expect(page.getByRole("alert")).toContainText("This notebook changed since you opened it", { timeout: 7_000 });
  relay.refuseSave = undefined;
  await page.getByRole("button", { name: "Reload" }).click();
  await expect(page.getByRole("alert")).toHaveCount(0);
  expect(relay.reads).toHaveLength(4);
  await expect(page.getByRole("textbox", { name: "Cell 1 text" })).toHaveText("# Late devices");
});

test("a save by another editor between the read and the edit ticket is what gets edited", async ({ page }) => {
  const relay = await open(page, { savedBetween: true });
  await page.getByRole("textbox", { name: "Cell 1 text" }).click();
  await page.keyboard.insertText("x");
  await expect.poll(() => relay.puts.length, { timeout: 7_000 }).toBe(1);
  expect(relay.puts[0]?.ifMatch).toBe('"v2"');
});

test("leaving while the notebook is read asks for no edit ticket", async ({ page }) => {
  const relay = await open(page, {
    refuseSave: { code: "KRISHIV_NOTEBOOK_CHANGED", class: "conflict", message: "changed" },
  });
  await page.getByRole("textbox", { name: "Cell 1 text" }).click();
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

/** The page's releases of its editing hold; `holder` is who edits before the page asks. */
async function presence(page: Page, holder?: Json): Promise<string[]> {
  const released: string[] = [];
  await page.route(
    (url) => url.pathname.endsWith(`/notebook-presence/${FILE}`),
    async (route: Route) => {
      if (route.request().method() !== "DELETE") return route.fulfill({ json: { file_id: FILE, holder } });
      released.push(route.request().url());
      return route.fulfill({ status: 204 });
    },
  );
  return released;
}

/** Holds the notebook's read after the edit ticket, and answers it with `status`. */
async function secondRead(page: Page, status?: number): Promise<{ asked: () => boolean; answer: () => void }> {
  let reads = 0;
  let answer = (): void => {};
  const held = new Promise<void>((done) => (answer = done));
  await page.route(
    (url) => url.pathname === `/k/notebooks/${FILE}`,
    async (route: Route) => {
      if (route.request().method() !== "GET" || ++reads !== 2) return route.fallback();
      await held;
      if (status === undefined) return route.fallback();
      return route.fulfill({ status, json: { error: { code: "internal", message: "no" } } });
    },
  );
  return { asked: () => reads === 2, answer: () => answer() };
}

for (const other of [false, true]) {
  const what = other ? "leaves another tab's hold alone" : "gives editing back at once";
  test(`leaving during the read under the edit ticket ${what}`, async ({ page }) => {
    let released: string[] = [];
    let read = { asked: () => false, answer: () => {} };
    await open(page, {
      held: true,
      before: async () => {
        released = await presence(page, other ? { id: "m-1", name: "Asha" } : undefined);
        read = await secondRead(page);
      },
    });
    await expect.poll(() => read.asked()).toBe(true);
    await page.getByRole("link", { name: "Home" }).first().click();
    await expect(page.getByRole("heading", { level: 1, name: "late devices" })).toHaveCount(0);
    // The read is still on its way.
    await page.waitForTimeout(500);
    expect(released).toHaveLength(other ? 0 : 1);
    read.answer();
    await page.waitForTimeout(500);
    expect(released).toHaveLength(other ? 0 : 1);
  });
}

test("a failed read under the edit ticket gives editing back and renews nothing", async ({ page }) => {
  await page.clock.install();
  let released: string[] = [];
  let read = { asked: () => false, answer: () => {} };
  const relay = await open(page, {
    held: true,
    before: async () => {
      released = await presence(page);
      read = await secondRead(page, 500);
    },
  });
  await expect.poll(() => read.asked()).toBe(true);
  read.answer();
  await expect.poll(() => released.length).toBe(1);
  const tickets = relay.tickets.length;
  await page.clock.runFor(100_000);
  expect(relay.tickets).toHaveLength(tickets);
});

const leaveNotebook = async (page: Page): Promise<void> => {
  await page.getByRole("link", { name: "Home" }).first().click();
  await expect(page.getByRole("heading", { level: 1, name: "late devices" })).toHaveCount(0);
};
const askedToEdit = (relay: Relay): boolean => relay.tickets.some((t) => t.right === "edit");

// The first tab's presence read is still on its way when the second tab opens.
for (const elsewhere of [false, true]) {
  const what = elsewhere ? "neither gives another device's hold back" : "only the last to leave gives editing back";
  test(`of two tabs that open at once, ${what}`, async ({ page }) => {
    const holder = elsewhere ? { id: "m-1", name: "Asha" } : undefined;
    let released: string[] = [];
    let reads = 0;
    let answer = (): void => {};
    const answered = new Promise<void>((done) => (answer = done));
    const first = await open(page, {
      held: true,
      before: async () => {
        released = await presence(page, holder);
        await page.route(
          (url) => url.pathname.endsWith(`/notebook-presence/${FILE}`),
          async (route: Route) => {
            if (route.request().method() !== "GET") return route.fallback();
            reads++;
            await answered;
            return route.fallback();
          },
        );
      },
    });
    await expect.poll(() => reads).toBe(1);
    const second = await page.context().newPage();
    // Would find no holder: it is not to ask.
    let releasedBySecond: string[] = [];
    const other = await open(second, {
      held: true,
      before: async () => (releasedBySecond = await presence(second)),
    });
    await second.waitForTimeout(500);
    expect(askedToEdit(other)).toBe(false);
    answer();
    await expect.poll(() => askedToEdit(first) && askedToEdit(other)).toBe(true);
    for (const tab of [page, second])
      await expect(tab.getByRole("heading", { level: 1, name: "late devices" })).toBeVisible();

    await leaveNotebook(page);
    await page.waitForTimeout(500);
    expect(released).toHaveLength(0);
    await leaveNotebook(second);
    await second.waitForTimeout(500);
    expect(releasedBySecond).toHaveLength(elsewhere ? 0 : 1);
  });
}

test("a tab that opens while another gives editing back asks to edit after it", async ({ page }) => {
  let releases = 0;
  let answer = (): void => {};
  const answered = new Promise<void>((done) => (answer = done));
  await open(page, {
    before: async () => {
      await presence(page);
      await page.route(
        (url) => url.pathname.endsWith(`/notebook-presence/${FILE}`),
        async (route: Route) => {
          if (route.request().method() !== "DELETE") return route.fallback();
          releases++;
          await answered;
          return route.fallback();
        },
      );
    },
  });
  await leaveNotebook(page);
  await expect.poll(() => releases).toBe(1);
  const second = await page.context().newPage();
  const other = await open(second, { held: true, before: async () => await presence(second) });
  await second.waitForTimeout(500);
  expect(askedToEdit(other)).toBe(false);
  answer();
  await expect.poll(() => askedToEdit(other)).toBe(true);
});

test("a reload that fails renews no ticket", async ({ page }) => {
  await page.clock.install();
  const relay = await open(page, {
    refuseSave: { code: "KRISHIV_NOTEBOOK_CHANGED", class: "conflict", message: "changed" },
  });
  await page.getByRole("textbox", { name: "Cell 1 text" }).click();
  await page.keyboard.insertText("x");
  await page.clock.runFor(7_000);
  await expect(page.getByRole("alert")).toContainText("This notebook changed since you opened it");
  let failed = false;
  await page.route(
    (url) => url.pathname === `/k/notebooks/${FILE}`,
    async (route: Route) => {
      failed = true;
      await route.fulfill({ status: 500, json: { error: { code: "internal", message: "no" } } });
    },
  );
  await page.getByRole("button", { name: "Reload" }).click();
  await expect.poll(() => failed).toBe(true);
  await page.waitForTimeout(500);
  const tickets = relay.tickets.length;
  await page.clock.runFor(100_000);
  expect(relay.tickets).toHaveLength(tickets);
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
  const editor = page.getByRole("textbox", { name: "Cell 1 text" });
  await editor.click();
  await page.keyboard.insertText("x");
  await expect(editor).toHaveText("# Late devices");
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
  await page.getByRole("button", { name: "More notebook actions" }).click();
  await page.getByRole("menuitem", { name: "Versions" }).click();
  return page.getByRole("region", { name: "Versions" }).getByRole("row");
}

test("Versions lists the kept versions, opens one read-only and restores it over the head's token", async ({
  page,
}) => {
  const relay = await open(page);
  // An edit not saved yet is written before the restore, so the restore names the head it made.
  await page.getByRole("textbox", { name: "Cell 1 text" }).click();
  await page.keyboard.press("End");
  await page.keyboard.insertText(" this week");
  const rows = await openVersions(page);
  await expect(rows).toHaveCount(4);
  await expect(rows.nth(1)).toContainText("Asha Rao");
  await expect(rows.nth(1)).toContainText("Current");
  await expect(rows.nth(2)).toContainText("Bea Lindqvist");
  await expect(rows.nth(3)).toContainText("Outside the platform");
  await expect(rows.nth(3)).toContainText("Changed outside");
  expect(relay.lists).toBe(1);
  expect(await axeProblems(page)).toEqual([]);

  await rows
    .nth(2)
    .getByRole("button", { name: /^Open the version of / })
    .click();
  const banner = page.getByRole("region", { name: /^Version of .* by Bea Lindqvist$/ });
  await expect(banner).toBeVisible();
  await expect(page.getByRole("heading", { name: /by Bea Lindqvist$/ })).toBeFocused();
  expect(relay.versionReads).toEqual(["s9 Bearer nbt-2"]);
  await expect(cells(page)).toHaveCount(2);
  const old = page.getByRole("textbox", { name: "Cell 1 text" });
  await expect(old).toHaveText("# Late devices (draft)");
  await old.click();
  await page.keyboard.insertText("x");
  await expect(old).toHaveText("# Late devices (draft)");
  // The page's own toolbar and cells wait behind the old version.
  await expect(page.getByRole("toolbar")).toHaveCount(0);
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
  // The new head is read again; the panel and the banner are gone.
  expect(relay.reads).toHaveLength(4);
  await expect(banner).toHaveCount(0);
  await expect(page.getByRole("region", { name: "Versions" })).toHaveCount(0);
  await expect(cells(page)).toHaveCount(3);
});

test("a restore over a moved head offers Reload; a version no longer kept says so", async ({ page }) => {
  const relay = await open(page);
  const rows = await openVersions(page);
  await rows
    .nth(2)
    .getByRole("button", { name: /^Open the version of / })
    .click();
  const restore = page.getByRole("button", { name: "Restore this version" });

  relay.refuseRestore = { code: "conflict", class: "KRISHIV_FILE_CHANGED", message: "changed" };
  await restore.click();
  const note = page.getByRole("status").filter({ hasText: "The notebook changed since you opened it" });
  await expect(note).toBeVisible();
  // Still on the old version: nothing was restored.
  await expect(page.getByRole("textbox", { name: "Cell 1 text" })).toHaveText("# Late devices (draft)");

  relay.refuseRestore = { code: "conflict", class: "KRISHIV_FILE_VERSION_GONE", message: "gone" };
  await restore.click();
  await expect(page.getByRole("status").filter({ hasText: "This version is no longer kept." })).toBeVisible();
  await expect.poll(() => relay.lists).toBe(2);

  await page.getByRole("button", { name: "Back to current" }).click();
  await expect(cells(page)).toHaveCount(3);
  await expect(page.getByRole("textbox", { name: "Cell 1 text" })).toHaveText("# Late devices");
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
  await rows
    .nth(2)
    .getByRole("button", { name: /^Open the version of / })
    .click();
  await expect(page.getByRole("heading", { name: /by Bea Lindqvist$/ })).toBeVisible();
  await expect(page.getByRole("button", { name: "Restore this version" })).toHaveCount(0);
});

const SESSIONS = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/notebook-sessions";
const runCellN = (page: Page, i: number) => cells(page).nth(i).getByRole("button", { name: "Run cell" }).click();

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
  await expect(all).toBeDisabled();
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
  await page.getByRole("textbox", { name: "Cell 1 text" }).click();
  await page.keyboard.press("End");
  await page.keyboard.insertText(" kept");
  const rows = await openVersions(page);
  await rows
    .nth(2)
    .getByRole("button", { name: /^Open the version of / })
    .click();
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
  const toolbar = page.getByRole("toolbar");
  await toolbar.getByRole("button", { name: /default/ }).click();
  await page.getByRole("menuitemradio", { name: /etl-m/ }).click();
  const alert = page.getByRole("alert").filter({ hasText: "The notebook could not move to etl-m" });
  await expect(alert).toContainText("It still runs on default.");
  await runCellN(page, 1);
  await expect.poll(() => relay.statements.length).toBe(1);
  expect(relay.statements[0]).toMatchObject({ compute: "default" });
  await expect(page.getByText("Done in 1.4 s")).toBeVisible();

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
  await page.getByRole("textbox", { name: "Cell 1 text" }).click();
  await page.keyboard.insertText("x");
  await page.close({ runBeforeUnload: true });
  await expect.poll(() => asked).toEqual(["beforeunload"]);
  // Staying, the save that began goes on.
  await expect(saveState(page)).toHaveText("Saved");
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
  await page.getByRole("textbox", { name: "Cell 1 text" }).click();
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
  await page.getByRole("textbox", { name: "Cell 1 text" }).click();
  await page.keyboard.press("End");
  await page.keyboard.insertText(" mine");
  await page.evaluate((href) => {
    const a = document.createElement("a");
    a.href = href;
    document.querySelector("main")?.append(a);
    a.click();
  }, `/w/acme/notebooks/${other}`);
  await expect(page.getByRole("heading", { level: 1, name: "other" })).toBeVisible();
  await expect(page.getByRole("textbox", { name: "Cell 1 text" })).toHaveText("# Late devices");
  await expect.poll(() => relay.puts.length).toBe(1);
  expect(relay.puts[0]?.text).toContain("# Late devices mine");
  expect(puts).toEqual([]);
});
