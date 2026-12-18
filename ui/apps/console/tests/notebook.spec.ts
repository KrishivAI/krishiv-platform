// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Notebook page: the notebook opens from the relay with an `edit`
// ticket and no cookie; SQL, Python and Markdown cells show; Jupyter's command keys add, change and delete cells;
// an edit is saved within 5 s with the version read as `If-Match`, code only; a stale version stops the saving with
// "Reload"; someone else editing opens it read-only with their name; a SQL cell runs on the notebook session's
// Connect session and shows its rows. Piece 4: Versions lists the kept versions, opens one read-only and restores it
// over the head's token.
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
  opts: { ticket?: { status: number; json: Json }; overrides?: Overrides; refuseSave?: Json } = {},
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
  await page.goto(`/w/acme/notebooks/${FILE}`);
  await stubs.settled();
  await expect(page.getByRole("heading", { level: 1, name: "late devices" })).toBeVisible();
  return relay;
}

/** The header's save state (the kernel's state is a status of its own). */
const saveState = (page: Page) => page.locator(".nb-head").getByRole("status");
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
  expect(relay.tickets[0]).toEqual({ file_id: FILE, right: "edit" });
  expect(relay.reads).toEqual([{ auth: "Bearer nbt-1", cookie: undefined }]);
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
  expect(put?.auth).toBe("Bearer nbt-1");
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

test("a SQL cell runs on the notebook session's Connect session and shows its rows", async ({ page }) => {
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
    { text: "SELECT device_id FROM samples.fleet.devices", compute: "default", session_id: "cs-7f3a", wait_timeout: 0 },
  ]);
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
  expect(relay.reads).toHaveLength(2);
  await expect(page.getByRole("textbox", { name: "Cell 1 text" })).toHaveText("# Late devices");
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
  expect(relay.tickets.map((t) => t.right)).toEqual(["edit", "read"]);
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
  await expect(page.getByRole("heading", { name: "Notebook not found" })).toBeVisible();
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
  expect(relay.versionReads).toEqual(["s9 Bearer nbt-1"]);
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
      path: "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/volumes/me.files/files/reports%2Flate%20devices.ipynb:restore",
      body: { version: "s9", if_version: "v2" },
    },
  ]);
  // The new head is read again; the panel and the banner are gone.
  expect(relay.reads).toHaveLength(2);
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
      return route.fulfill({ json: { ...NOTEBOOK_SESSION, compute: "etl-m", connect_session_id: "cs-new" } });
    },
  );
  const toolbar = page.getByRole("toolbar");
  await toolbar.getByRole("button", { name: /default/ }).click();
  await page.getByRole("menuitemradio", { name: /etl-m/ }).click();
  const alert = page.getByRole("alert").filter({ hasText: "The notebook could not move to etl-m" });
  await expect(alert).toContainText("It still runs on default.");
  await runCellN(page, 1);
  await expect.poll(() => relay.statements.length).toBe(1);
  expect(relay.statements[0]).toMatchObject({ compute: "default", session_id: "cs-7f3a" });
  await expect(page.getByText("Done in 1.4 s")).toBeVisible();

  refuse = false;
  await alert.getByRole("button", { name: "Try again" }).click();
  await expect(alert).toHaveCount(0);
  await expect.poll(() => moves).toEqual([{ compute: "etl-m" }, { compute: "etl-m" }]);
  await runCellN(page, 1);
  await expect.poll(() => relay.statements.length).toBe(2);
  expect(relay.statements[1]).toMatchObject({ compute: "etl-m", session_id: "cs-new" });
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
