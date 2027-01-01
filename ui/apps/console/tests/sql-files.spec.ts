// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The SQL editor's saved files (UI1-5b): a file of My files opens through the data plane with a ticket and no cookie;
// an edit is written 2 s after the last keystroke with the token the file showed; a new query becomes the first free
// "Untitled n.sql" and the address follows; a file saved by someone else since stops the saving until the person
// opens their version or saves theirs as a copy. File tabs hold the open files, are remembered per workspace, and a
// closed one comes back.
import { expect, test, type Page, type Route } from "@playwright/test";
import { followLink, MAY_CREATE_JOB, ME, stubApi, WORKSPACES } from "./stubs";

/** Where the browser keeps the open queries: one key for each person and workspace. */
const TABS_KEY = `krishiv.sqlTabs.${ME.id}.acme`;

type Json = Record<string, unknown>;
type Stored = { text: string; token: string };
type Put = { path: string; text: string; headers: Record<string, string> };

const CHANGED = { error: { code: "conflict", class: "KRISHIV_FILE_CHANGED", message: "Changed since you opened it" } };

/**
 * My files on the data plane, held in `files` (path → text and token). Every ticket asked for lands in `tickets`,
 * every read in `reads`, every write in `puts`; `refuse` makes the next writes of a path answer 409, `fail` 503, `failRead` its reads 503;
 * `slow.ms` holds every write's answer that long; `hold()` holds every write's answer until the function it returns
 * is called.
 */
async function myFiles(page: Page, files: Record<string, Stored>) {
  const tickets: Json[] = [];
  const reads: { path: string; headers: Record<string, string> }[] = [];
  const puts: Put[] = [];
  const refuse = new Set<string>();
  const fail = new Set<string>();
  const failRead = new Set<string>();
  const slow = { ms: 0 };
  let held: Promise<void> | undefined;
  const hold = (): (() => void) => {
    let release = () => {};
    held = new Promise<void>((r) => (release = r));
    return () => {
      held = undefined;
      release();
    };
  };
  let n = 0;
  await page.route(
    (url) => url.pathname === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/tickets",
    async (route: Route) => {
      const b = JSON.parse(route.request().postData() ?? "{}") as Json;
      tickets.push({ ...b, cookie: (await route.request().allHeaders())["cookie"] });
      const path = encodeURIComponent(String(b.path));
      return route.fulfill({
        json: { ticket: `tk-${++n}`, url: `/data/v1/acme/me.files/${path}`, expires_at: "2026-11-29T18:00:00Z" },
      });
    },
  );
  await page.route(
    (url) => url.pathname.startsWith("/data/v1/acme/me.files/"),
    async (route: Route) => {
      const req = route.request();
      const path = decodeURIComponent(new URL(req.url()).pathname.slice("/data/v1/acme/me.files/".length));
      const headers = await req.allHeaders();
      if (req.method() === "GET") {
        reads.push({ path, headers });
        if (failRead.has(path))
          return route.fulfill({ status: 503, json: { error: { code: "UNAVAILABLE", message: "down" } } });
        const f = files[path];
        if (!f) return route.fulfill({ status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } } });
        return route.fulfill({ body: f.text, headers: { "Content-Type": "text/plain", ETag: `"${f.token}"` } });
      }
      const text = req.postData() ?? "";
      puts.push({ path, text, headers });
      if (slow.ms) await new Promise((r) => setTimeout(r, slow.ms));
      if (held) await held;
      if (fail.has(path))
        return route.fulfill({ status: 503, json: { error: { code: "UNAVAILABLE", message: "down" } } });
      const f = files[path];
      const ifMatch = headers["if-match"];
      if (refuse.has(path) || (headers["if-none-match"] === "*" ? f : !f || ifMatch !== `"${f.token}"`))
        return route.fulfill({ status: 409, json: CHANGED });
      const token = `v${puts.length}`;
      files[path] = { text, token };
      return route.fulfill({
        json: { file_id: `fil-${path}`, path, version: `s${puts.length}`, version_token: token },
      });
    },
  );
  return { tickets, reads, puts, refuse, fail, failRead, slow, hold };
}

async function openEditor(page: Page, path: string, files: Record<string, Stored> = {}) {
  const url = test.info().project.use.baseURL ?? "http://127.0.0.1:4173";
  await page.context().addCookies([{ name: "krishiv_session", value: "s1", url }]);
  const stubs = await stubApi(page, MAY_CREATE_JOB);
  const fs = await myFiles(page, files);
  await page.goto(path);
  await stubs.settled();
  const editor = page.getByRole("textbox", { name: "SQL statement" });
  await expect(editor).toBeVisible();
  return { ...fs, editor };
}

const tablist = (page: Page) => page.getByRole("tablist", { name: "Open queries" });
const fileName = (page: Page) => page.getByRole("heading", { level: 1 });
const tabNames = (page: Page) => tablist(page).getByRole("tab").locator(".nm");
const saved = (page: Page) => page.locator(".sqlx-saved");

test("a file opens through the data plane with a ticket and no cookie, and an edit saves 2 s later", async ({
  page,
}) => {
  const fs = await openEditor(page, "/w/acme/sql/q/late%20devices.sql", {
    "q/late devices.sql": { text: "SELECT region FROM samples.fleet.devices", token: "t1" },
  });
  await expect(fs.editor).toContainText("SELECT region FROM samples.fleet.devices");
  await expect(saved(page)).toHaveText("Saved in My files");
  await expect(fileName(page)).toHaveText("late devices.sql");
  expect(fs.tickets[0]).toMatchObject({ kind: "files", volume: "me.files", path: "q/late devices.sql", mode: "read" });
  expect(fs.tickets[0]?.cookie).toContain("krishiv_session=s1");
  expect(fs.reads[0]?.headers["authorization"]).toBe("Ticket tk-1");
  expect(fs.reads[0]?.headers["cookie"]).toBeUndefined();

  // The browser's clock stands still from the keystroke on: the 2 s are counted from the edit, not from when the
  // test saw it.
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.clock.pauseAt(await page.evaluate(() => Date.now() + 1));
  await page.keyboard.insertText(" LIMIT 5");
  await expect(saved(page)).toHaveText("Not saved");
  await page.clock.runFor(1_999);
  await page.waitForTimeout(200);
  expect(fs.puts).toHaveLength(0);
  await page.clock.runFor(1);
  await expect.poll(() => fs.puts.length).toBe(1);
  await page.clock.resume();
  const put = fs.puts[0];
  expect(put?.path).toBe("q/late devices.sql");
  expect(put?.text).toBe("SELECT region FROM samples.fleet.devices LIMIT 5");
  expect(put?.headers["if-match"]).toBe('"t1"');
  expect(put?.headers["x-amz-checksum-sha256"]).toMatch(/^[A-Za-z0-9+/]{43}=$/);
  expect(put?.headers["authorization"]).toBe("Ticket tk-2");
  expect(put?.headers["cookie"]).toBeUndefined();
  expect(fs.tickets[1]).toMatchObject({ path: "q/late devices.sql", mode: "write" });
  await expect(saved(page)).toHaveText("Saved in My files");

  // The next write sends the token the last one answered.
  await page.keyboard.insertText(";");
  await expect.poll(() => fs.puts.length, { timeout: 5_000 }).toBe(2);
  expect(fs.puts[1]?.headers["if-match"]).toBe('"v1"');
});

test("an untouched new query is never saved; a typed one becomes the first free Untitled name", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql", { "Untitled.sql": { text: "SELECT 0", token: "t0" } });
  await page.waitForTimeout(2_500);
  expect(fs.puts).toEqual([]);
  await expect(fileName(page)).toHaveText("New query");

  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.insertText("SELECT 42");
  await expect(page).toHaveURL(/\/w\/acme\/sql\/Untitled%202\.sql$/, { timeout: 5_000 });
  expect(fs.puts.map((p) => [p.path, p.headers["if-none-match"], p.headers["if-match"]])).toEqual([
    ["Untitled.sql", "*", undefined],
    ["Untitled 2.sql", "*", undefined],
  ]);
  await expect(saved(page)).toHaveText("Saved in My files");
  await expect(fileName(page)).toHaveText("Untitled 2.sql");
  expect(fs.reads).toEqual([]); // the address followed the save; nothing was opened again
  await expect(fs.editor).toContainText("SELECT 42");
});

test("a table's Query opens a new query with the table, past the remembered tab, saved only once edited", async ({
  page,
}) => {
  const fs = await openEditor(page, "/w/acme/sql/a.sql", { "a.sql": { text: "SELECT 0", token: "t0" } });
  await expect(fs.editor).toContainText("SELECT 0");
  await page.goto("/w/acme/sql?from=main.sales.order");
  await expect(page).toHaveURL(/\/w\/acme\/sql\/?$/);
  await expect(tabNames(page)).toHaveText(["a.sql", "New query"]);
  await expect(fileName(page)).toHaveText("New query");
  await expect(fs.editor).toContainText("FROM main.sales.`order`");
  await expect(fs.editor).not.toContainText("current_date");
  await page.waitForTimeout(2_500);
  expect(fs.puts).toEqual([]);
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText("0");
  await expect(page).toHaveURL(/\/w\/acme\/sql\/Untitled\.sql$/, { timeout: 5_000 });
  expect(fs.puts.map((p) => p.text)).toEqual(["SELECT *\nFROM main.sales.`order`\nLIMIT 1000"]);
});

test("a file saved as a copy leaves the new query's unsaved text alone", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql", { "late.sql": { text: "SELECT 1", token: "t1" } });
  fs.fail.add("Untitled.sql");
  await fs.editor.click();
  await page.keyboard.insertText("SELECT 'draft'");
  await expect.poll(() => fs.puts.length, { timeout: 5_000 }).toBeGreaterThan(0);
  await followLink(page, "/w/acme/sql/late.sql");
  await expect(fs.editor).toContainText("SELECT 1");
  fs.refuse.add("late.sql");
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(" + 1");
  const alert = page.getByRole("alert").filter({ hasText: "Changed since you opened it" });
  await alert.getByRole("button", { name: "Save mine as a copy" }).click();
  await expect(page).toHaveURL(/late%20\(copy\)\.sql$/);
  await followLink(page, "/w/acme/sql");
  await expect(fs.editor).toContainText("SELECT 'draft'");
});

test("a file saved by someone else since stops the saving; Save mine as a copy keeps both", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/late.sql", { "late.sql": { text: "SELECT 1", token: "t1" } });
  await expect(saved(page)).toHaveText("Saved in My files");
  fs.refuse.add("late.sql");
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(" + 1");
  const alert = page.getByRole("alert").filter({ hasText: "Changed since you opened it" });
  await expect(alert).toBeVisible({ timeout: 5_000 });
  await expect(alert).toContainText("Someone saved late.sql after you opened it.");

  // Nothing is retried blindly.
  await page.keyboard.insertText(" + 2");
  await page.waitForTimeout(2_500);
  expect(fs.puts).toHaveLength(1);

  await alert.getByRole("button", { name: "Save mine as a copy" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql\/late%20\(copy\)\.sql$/);
  expect(fs.puts[1]).toMatchObject({ path: "late (copy).sql", text: "SELECT 1 + 1 + 2" });
  expect(fs.puts[1]?.headers["if-none-match"]).toBe("*");
  await expect(alert).toBeHidden();
  await expect(saved(page)).toHaveText("Saved in My files");
});

test("Open their version replaces the text with the file's and saving goes on from its token", async ({ page }) => {
  const files = { "late.sql": { text: "SELECT 1", token: "t1" } };
  const fs = await openEditor(page, "/w/acme/sql/late.sql", files);
  await expect(saved(page)).toHaveText("Saved in My files");
  files["late.sql"] = { text: "SELECT 'theirs'", token: "t9" }; // someone else saves
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(" + 1");
  const alert = page.getByRole("alert").filter({ hasText: "Changed since you opened it" });
  await expect(alert).toBeVisible({ timeout: 5_000 });
  await alert.getByRole("button", { name: "Open their version" }).click();
  await expect(fs.editor).toContainText("SELECT 'theirs'");
  await expect(alert).toBeHidden();
  await expect(saved(page)).toHaveText("Saved in My files");
  await expect(fs.editor).toBeFocused(); // the button is gone; the focus goes back to the text
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(";");
  await expect.poll(() => fs.puts.length, { timeout: 5_000 }).toBe(2);
  expect(fs.puts[1]).toMatchObject({ path: "late.sql", text: "SELECT 'theirs';" });
  expect(fs.puts[1]?.headers["if-match"]).toBe('"t9"');
});

test("a file whose text is not written keeps its tab: it moves on once a save goes through, or on Leave without saving", async ({
  page,
}) => {
  const fs = await openEditor(page, "/w/acme/sql/b.sql", {
    "a.sql": { text: "SELECT 1", token: "ta" },
    "b.sql": { text: "SELECT 'b'", token: "tb" },
  });
  await page.goto("/w/acme/sql/a.sql");
  await expect(saved(page)).toHaveText("Saved in My files");
  const stuck = page.getByRole("alert").filter({ hasText: "Not saved, so this tab stays" });

  // A failed save: the move is refused and says why; the typing stays in the editor.
  fs.fail.add("a.sql");
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(" + 1");
  await expect(saved(page)).toContainText("Couldn't save", { timeout: 5_000 });
  await tablist(page).getByRole("tab", { name: "b.sql" }).click();
  await expect(stuck).toBeVisible();
  await expect(stuck).toContainText("Your changes to a.sql are not saved.");
  await expect(page).toHaveURL(/\/w\/acme\/sql\/a\.sql$/);
  await expect(fs.editor).toContainText("SELECT 1 + 1");

  // Once a write goes through, the move does too, and the file holds the typing.
  fs.fail.delete("a.sql");
  await saved(page).getByRole("button", { name: "Save again" }).click();
  await expect(stuck).toBeHidden();
  await tablist(page).getByRole("tab", { name: "b.sql" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql\/b\.sql$/);
  await tablist(page).getByRole("tab", { name: "a.sql" }).click();
  await expect(fs.editor).toContainText("SELECT 1 + 1");

  // Typing then a move at once: the move waits for the write, then goes.
  await expect(saved(page)).toHaveText("Saved in My files");
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(" + 2");
  await tablist(page).getByRole("tab", { name: "b.sql" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql\/b\.sql$/);
  expect(fs.puts.at(-1)).toMatchObject({ path: "a.sql", text: "SELECT 1 + 1 + 2" });

  // A conflict holds the tab as well; Leave without saving goes.
  await tablist(page).getByRole("tab", { name: "a.sql" }).click();
  // "Saved" alone may still be b.sql's: a.sql's text says it is open (the editor is read-only until then).
  await expect(fs.editor).toContainText("SELECT 1 + 1 + 2");
  await expect(saved(page)).toHaveText("Saved in My files");
  fs.refuse.add("a.sql");
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(" + 3");
  await expect(page.getByRole("alert").filter({ hasText: "Changed since you opened it" })).toBeVisible({
    timeout: 5_000,
  });
  await tablist(page).getByRole("tab", { name: "b.sql" }).click();
  await expect(stuck).toBeVisible();
  await expect(page).toHaveURL(/\/w\/acme\/sql\/a\.sql$/);
  await stuck.getByRole("button", { name: "Leave without saving" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql\/b\.sql$/);
  await expect(fs.editor).toContainText("SELECT 'b'");
});

test("coming back to a new query whose first save is still on its way saves it once", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/a.sql", { "a.sql": { text: "SELECT 'a'", token: "ta" } });
  await expect(fs.editor).toContainText("SELECT 'a'");
  await page.getByRole("complementary", { name: "Tables" }).getByRole("link", { name: "New query" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql$/);
  const release = fs.hold();
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.insertText("SELECT 42");
  await tablist(page).getByRole("tab", { name: "a.sql" }).click(); // the new query's first save starts now
  await expect(page).toHaveURL(/\/w\/acme\/sql\/a\.sql$/);
  await expect.poll(() => fs.puts.length).toBe(1);
  await tablist(page).getByRole("tab", { name: "New query" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql$/);
  await expect(fs.editor).toContainText("SELECT 42");
  // Still on its way when the tab came back: the save in flight is the one the tab follows.
  expect(fs.puts.map((p) => p.path)).toEqual(["Untitled.sql"]);
  release();
  await expect(page).toHaveURL(/\/w\/acme\/sql\/Untitled\.sql$/, { timeout: 5_000 });
  await expect(tabNames(page)).toHaveText(["a.sql", "Untitled.sql"]);
  await page.waitForTimeout(2_500);
  expect(fs.puts.map((p) => p.path)).toEqual(["Untitled.sql"]);
});

test("a file that is not there says so and offers a new query", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/gone.sql");
  await expect(page.getByText("This file is not in your files")).toBeVisible();
  await expect(fs.editor).toHaveAttribute("aria-readonly", "true");
  await page.getByRole("main").getByRole("link", { name: "New query" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql$/);
  await expect(page.getByText("This file is not in your files")).toBeHidden();
  await expect(fileName(page)).toHaveText("New query");
});

/** Every statement call the page starts by its path. */
function statementPosts(page: Page): string[] {
  const posts: string[] = [];
  page.on("request", (r) => {
    const path = new URL(r.url()).pathname;
    if (r.method() === "POST" && /\/statements$/.test(path)) posts.push(path);
  });
  return posts;
}

for (const [what, url, setup] of [
  ["missing", "/w/acme/sql/gone.sql", () => {}],
  ["failed to open", "/w/acme/sql/down.sql", (fs: { failRead: Set<string> }) => fs.failRead.add("down.sql")],
] as const) {
  test(`a file that is ${what} cannot be run: the button is off and Ctrl Enter sends nothing`, async ({ page }) => {
    const posts = statementPosts(page);
    const fs = await openEditor(page, "/w/acme/sql/a.sql", {
      "a.sql": { text: "SELECT 'a'", token: "ta" },
      "down.sql": { text: "SELECT 'down'", token: "td" },
    });
    await expect(fs.editor).toContainText("SELECT 'a'");
    setup(fs);
    await page.goto(url);
    await expect(fs.editor).toHaveAttribute("aria-readonly", "true");
    if (what === "missing") await expect(page.getByText("This file is not in your files")).toBeVisible();
    else await expect(page.getByRole("alert")).toBeVisible();
    await expect(page.getByRole("button", { name: "Run", exact: true })).toBeDisabled();
    await fs.editor.click();
    await page.keyboard.press("ControlOrMeta+Enter");
    await page.waitForTimeout(300);
    expect(posts).toEqual([]);
  });
}

test("undo starts over when another file opens: Ctrl Z in b.sql leaves b's text", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/b.sql", {
    "a.sql": { text: "SELECT 1", token: "ta" },
    "b.sql": { text: "SELECT 'b'", token: "tb" },
  });
  await page.goto("/w/acme/sql/a.sql");
  await expect(saved(page)).toHaveText("Saved in My files");
  // Deleting at the end: undoing it inserts at the end, a place the next file's text also has.
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.press("Backspace");
  await page.keyboard.press("Backspace");
  await expect(fs.editor).toHaveText("SELECT");
  await tablist(page).getByRole("tab", { name: "b.sql" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql\/b\.sql$/, { timeout: 5_000 });
  await expect(fs.editor).toHaveText("SELECT 'b'");
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+z");
  await page.waitForTimeout(200);
  await expect(fs.editor).toHaveText("SELECT 'b'");
});

test("leaving the console with typing not yet saved asks first", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/late.sql", { "late.sql": { text: "SELECT 1", token: "t1" } });
  await expect(saved(page)).toHaveText("Saved in My files");
  await fs.editor.click();
  await page.keyboard.insertText("x");
  let asked = false;
  page.on("dialog", (d) => {
    asked = d.type() === "beforeunload";
    void d.dismiss();
  });
  await page.close({ runBeforeUnload: true });
  await expect.poll(() => asked).toBe(true);
});

test("signing out with typing not yet saved asks once, and then nothing holds the page", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/late.sql", { "late.sql": { text: "SELECT 1", token: "t1" } });
  await expect(saved(page)).toHaveText("Saved in My files");
  fs.hold();
  await fs.editor.click();
  await page.keyboard.insertText("x");
  const asked: string[] = [];
  page.on("dialog", (d) => {
    asked.push(d.type());
    // The browser's own question is answered with Stay.
    void (d.type() === "confirm" ? d.accept() : d.dismiss());
  });
  await page.getByRole("button", { name: /^Signed in as Asha Rao/ }).click();
  await page.getByRole("menuitem", { name: "Sign out", exact: true }).click();
  await expect(page).toHaveURL(/\/login$/);
  expect(asked).toEqual(["confirm"]);
});

test("file tabs: each opened file gets a tab, a close goes to the neighbour, and the closed tab comes back", async ({
  page,
}) => {
  const fs = await openEditor(page, "/w/acme/sql/a.sql", {
    "a.sql": { text: "SELECT 'a'", token: "ta" },
    "b.sql": { text: "SELECT 'b'", token: "tb" },
    "c.sql": { text: "SELECT 'c'", token: "tc" },
  });
  await expect(fs.editor).toContainText("SELECT 'a'");
  await page.goto("/w/acme/sql/b.sql");
  await expect(fs.editor).toContainText("SELECT 'b'");
  await page.goto("/w/acme/sql/c.sql");
  await expect(fs.editor).toContainText("SELECT 'c'");
  await expect(tabNames(page)).toHaveText(["a.sql", "b.sql", "c.sql"]);
  await expect(fileName(page)).toHaveText("c.sql");

  // A click opens the tab's file; the address follows.
  await tablist(page).getByRole("tab", { name: "a.sql" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql\/a\.sql$/);
  await expect(fs.editor).toContainText("SELECT 'a'");

  // Closing the open tab goes to its right neighbour; no reopen until something was closed.
  await expect(page.getByRole("button", { name: "Reopen closed tab" })).toBeHidden();
  await tablist(page).getByRole("tab", { name: "a.sql" }).locator(".x").click();
  await expect(page).toHaveURL(/\/w\/acme\/sql\/b\.sql$/);
  await expect(tabNames(page)).toHaveText(["b.sql", "c.sql"]);
  await expect(fs.editor).toContainText("SELECT 'b'");

  // Closing another tab keeps the open one.
  await tablist(page).getByRole("tab", { name: "c.sql" }).locator(".x").click();
  await expect(tablist(page)).toBeHidden(); // one open file is named by the heading alone
  await expect(fileName(page)).toHaveText("b.sql");
  await expect(page).toHaveURL(/\/w\/acme\/sql\/b\.sql$/);

  // The newest closed tab comes back first: Alt Shift T, also with one file open, then the button.
  await page.keyboard.press("Alt+Shift+T");
  await expect(page).toHaveURL(/\/w\/acme\/sql\/c\.sql$/);
  await expect(fs.editor).toContainText("SELECT 'c'");
  await page.getByRole("button", { name: "Reopen closed tab" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql\/a\.sql$/);
  await expect(tabNames(page)).toHaveText(["b.sql", "c.sql", "a.sql"]);
  await expect(page.getByRole("button", { name: "Reopen closed tab" })).toBeHidden();

  // Closing the last tab leaves a new query.
  for (const name of ["b.sql", "c.sql"]) await tablist(page).getByRole("tab", { name }).locator(".x").click();
  await expect(tablist(page)).toBeHidden();
  await expect(fileName(page)).toHaveText("a.sql");
  expect(fs.puts).toEqual([]); // nothing was typed, so nothing was written
});

test("file tabs: the keyboard moves between tabs, Enter opens one and Delete closes it", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/a.sql", {
    "a.sql": { text: "SELECT 'a'", token: "ta" },
    "b.sql": { text: "SELECT 'b'", token: "tb" },
  });
  await expect(fs.editor).toContainText("SELECT 'a'");
  await page.goto("/w/acme/sql/b.sql");
  await expect(fs.editor).toContainText("SELECT 'b'");
  const tab = (name: string) => tablist(page).getByRole("tab", { name });
  await expect(tab("b.sql")).toHaveAttribute("tabindex", "0");
  await expect(tab("a.sql")).toHaveAttribute("tabindex", "-1");

  await tab("b.sql").focus();
  await page.keyboard.press("ArrowRight"); // wraps to the first
  await expect(tab("a.sql")).toBeFocused();
  await expect(page).toHaveURL(/\/w\/acme\/sql\/b\.sql$/); // moving the focus opens nothing
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/\/w\/acme\/sql\/a\.sql$/);
  await expect(fs.editor).toContainText("SELECT 'a'");

  await tab("a.sql").focus();
  await page.keyboard.press("Delete");
  await expect(page).toHaveURL(/\/w\/acme\/sql\/b\.sql$/);
  // One open query is named by the heading alone, so the focus goes to its text.
  await expect(tablist(page)).toBeHidden();
  await expect(fileName(page)).toHaveText("b.sql");
  await expect(fs.editor).toBeFocused();
});

test("file tabs: a new query's tab takes its file's name in place, and the tabs are there after a reload", async ({
  page,
}) => {
  const fs = await openEditor(page, "/w/acme/sql/a.sql", { "a.sql": { text: "SELECT 'a'", token: "ta" } });
  await expect(fs.editor).toContainText("SELECT 'a'");
  await page.getByRole("complementary", { name: "Tables" }).getByRole("link", { name: "New query" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql$/);
  await expect(tabNames(page)).toHaveText(["a.sql", "New query"]);
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.insertText("SELECT 42");
  await expect(page).toHaveURL(/\/w\/acme\/sql\/Untitled\.sql$/, { timeout: 5_000 });
  await expect(tabNames(page)).toHaveText(["a.sql", "Untitled.sql"]);

  // The list and the tab that showed are remembered (paths only); the editor's bare address opens that tab.
  const stored = await page.evaluate((key) => localStorage.getItem(key), TABS_KEY);
  expect(JSON.parse(stored ?? "null")).toEqual({ tabs: ["a.sql", "Untitled.sql"], active: "Untitled.sql" });
  await page.goto("/w/acme/sql");
  await expect(page).toHaveURL(/\/w\/acme\/sql\/Untitled\.sql$/);
  await expect(fs.editor).toContainText("SELECT 42");
  await expect(tabNames(page)).toHaveText(["a.sql", "Untitled.sql"]);
});

const nav = (page: Page) => page.getByRole("navigation", { name: "Workspace" });

test("leaving the SQL page while a new query's first save is on its way, and coming back, saves it once", async ({
  page,
}) => {
  const fs = await openEditor(page, "/w/acme/sql/a.sql", { "a.sql": { text: "SELECT 'a'", token: "ta" } });
  await expect(fs.editor).toContainText("SELECT 'a'");
  await page.getByRole("complementary", { name: "Tables" }).getByRole("link", { name: "New query" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql$/);
  const release = fs.hold();
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.insertText("SELECT 42");
  await nav(page).getByRole("link", { name: "Activity" }).click(); // the new query's first save starts now
  await expect(page).toHaveURL(/\/w\/acme\/activity$/);
  await expect.poll(() => fs.puts.length).toBe(1);
  await nav(page).getByRole("link", { name: "SQL" }).click();
  // The returning editor waits for that save, which is still held.
  await expect(page.getByRole("status").filter({ hasText: /^Opening / })).toBeVisible();
  release();
  // The new page waits for that save and opens the file it made.
  await expect(page).toHaveURL(/\/w\/acme\/sql\/Untitled\.sql$/, { timeout: 5_000 });
  await expect(fs.editor).toContainText("SELECT 42");
  await expect(tabNames(page)).toHaveText(["a.sql", "Untitled.sql"]);
  await page.waitForTimeout(2_500);
  expect(fs.puts.map((p) => p.path)).toEqual(["Untitled.sql"]);
});

test("coming back on a file's address while a new query's first save is on its way, its tab takes the file's name", async ({
  page,
}) => {
  const fs = await openEditor(page, "/w/acme/sql/a.sql", { "a.sql": { text: "SELECT 'a'", token: "ta" } });
  await expect(fs.editor).toContainText("SELECT 'a'");
  await page.getByRole("complementary", { name: "Tables" }).getByRole("link", { name: "New query" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql$/);
  fs.slow.ms = 2_000;
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.insertText("SELECT 42");
  await nav(page).getByRole("link", { name: "Activity" }).click(); // the new query's first save starts now
  await expect(page).toHaveURL(/\/w\/acme\/activity$/);
  await page.evaluate(() => history.go(-2)); // back to a.sql, past the new query's address
  await expect(page).toHaveURL(/\/w\/acme\/sql\/a\.sql$/);
  await expect(fs.editor).toContainText("SELECT 'a'");
  await expect(tabNames(page)).toHaveText(["a.sql", "Untitled.sql"], { timeout: 5_000 });
  await expect(page).toHaveURL(/\/w\/acme\/sql\/a\.sql$/);
  const stored = await page.evaluate((key) => localStorage.getItem(key), TABS_KEY);
  expect(JSON.parse(stored ?? "null")).toEqual({ tabs: ["a.sql", "Untitled.sql"], active: "a.sql" });
  await tablist(page).getByRole("tab", { name: "Untitled.sql" }).click();
  await expect(fs.editor).toContainText("SELECT 42");
  await page.waitForTimeout(2_500);
  expect(fs.puts.map((p) => p.path)).toEqual(["Untitled.sql"]);
});

test("another workspace while a new query's first save is on its way, and back: one file, its tab named", async ({
  page,
}) => {
  const fs = await openEditor(page, "/w/acme/sql/a.sql", { "a.sql": { text: "SELECT 'a'", token: "ta" } });
  await expect(fs.editor).toContainText("SELECT 'a'");
  await page.getByRole("complementary", { name: "Tables" }).getByRole("link", { name: "New query" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql$/);
  fs.slow.ms = 2_000;
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.insertText("SELECT 42");
  await followLink(page, "/w/beta"); // the new query's first save starts now
  await expect(page).toHaveURL(/\/w\/beta$/);
  await followLink(page, "/w/acme");
  await expect(page).toHaveURL(/\/w\/acme$/);
  await nav(page).getByRole("link", { name: "SQL" }).click();
  // The SQL page waits for that save and opens the file it made.
  await expect(page).toHaveURL(/\/w\/acme\/sql\/Untitled\.sql$/, { timeout: 5_000 });
  await expect(fs.editor).toContainText("SELECT 42");
  await expect(tabNames(page)).toHaveText(["a.sql", "Untitled.sql"]);
  await page.waitForTimeout(2_500);
  expect(fs.puts.map((p) => p.path)).toEqual(["Untitled.sql"]);
});

test("a held move whose write is slow says so, then goes once the write is through", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/b.sql", {
    "a.sql": { text: "SELECT 1", token: "ta" },
    "b.sql": { text: "SELECT 'b'", token: "tb" },
  });
  await page.goto("/w/acme/sql/a.sql");
  await expect(saved(page)).toHaveText("Saved in My files");
  fs.slow.ms = 3_000;
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(" + 1");
  await tablist(page).getByRole("tab", { name: "b.sql" }).click();
  const slow = page.getByRole("alert").filter({ hasText: "Still saving, so this tab stays" });
  await expect(slow).toBeVisible({ timeout: 2_500 });
  await expect(page).toHaveURL(/\/w\/acme\/sql\/a\.sql$/);
  await expect(page).toHaveURL(/\/w\/acme\/sql\/b\.sql$/, { timeout: 5_000 });
  await expect(slow).toBeHidden();
  expect(fs.puts.map((p) => p.text)).toEqual(["SELECT 1 + 1"]);
});

test("Back held by a write on its way goes back once written, and Forward still leads to the file", async ({
  page,
}) => {
  const fs = await openEditor(page, "/w/acme/sql/b.sql", {
    "a.sql": { text: "SELECT 1", token: "ta" },
    "b.sql": { text: "SELECT 'b'", token: "tb" },
  });
  await page.goto("/w/acme/sql/a.sql");
  await tablist(page).getByRole("tab", { name: "b.sql" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql\/b\.sql$/);
  // "Saved" alone may still be a.sql's: b.sql's text says it is open (the editor is read-only until then).
  await expect(fs.editor).toContainText("SELECT 'b'");
  await expect(saved(page)).toHaveText("Saved in My files");
  fs.slow.ms = 2_000;
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(" + 1");
  // The edit is in the editor before Back: a tab click is page input, queued behind the typing, but `goBack` goes
  // through the browser and can reach the page first, and Back with nothing typed yet is not held (nightly
  // 2026-12-09, loaded runner: no write at all).
  await expect(fs.editor).toContainText("SELECT 'b' + 1");
  await page.goBack();
  // A held Back still shows a.sql's address for a moment (the browser moved; Kit puts b.sql back), so the address
  // alone passes before anything is written (no write yet, the tab still on b.sql). The
  // write starts, the address is b.sql's while it is on its way, and only then does Back go through.
  await expect.poll(() => fs.puts.map((p) => p.text)).toEqual(["SELECT 'b' + 1"]);
  await expect(page).toHaveURL(/\/w\/acme\/sql\/b\.sql$/);
  await expect(saved(page)).toHaveText("Saving…");
  await expect(page).toHaveURL(/\/w\/acme\/sql\/a\.sql$/, { timeout: 5_000 });
  expect(fs.puts.map((p) => p.text)).toEqual(["SELECT 'b' + 1"]);
  // The replay went back through history: b.sql is still ahead, not a new entry behind.
  await page.goForward();
  await expect(page).toHaveURL(/\/w\/acme\/sql\/b\.sql$/);
  await expect(fs.editor).toContainText("SELECT 'b' + 1");
});

test("closing a conflicted tab holds it; Leave without saving closes it and writes nothing", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/b.sql", {
    "a.sql": { text: "SELECT 1", token: "ta" },
    "b.sql": { text: "SELECT 'b'", token: "tb" },
  });
  await page.goto("/w/acme/sql/a.sql");
  await expect(saved(page)).toHaveText("Saved in My files");
  fs.refuse.add("a.sql");
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(" + 3");
  await expect(page.getByRole("alert").filter({ hasText: "Changed since you opened it" })).toBeVisible({
    timeout: 5_000,
  });
  const writes = fs.puts.length;
  await tablist(page).getByRole("tab", { name: "a.sql" }).getByTitle("Close a.sql").click();
  const stuck = page.getByRole("alert").filter({ hasText: "Not saved, so this tab stays" });
  await expect(stuck).toBeVisible();
  await expect(tabNames(page)).toContainText(["a.sql"]);
  await stuck.getByRole("button", { name: "Leave without saving" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql\/b\.sql$/);
  await expect(tablist(page)).toBeHidden();
  await expect(fileName(page)).toHaveText("b.sql");
  await page.waitForTimeout(2_500);
  expect(fs.puts.length).toBe(writes);
});

test("a server without files (the ticket route answers 404): no Couldn't save, a refresh asks first, and a move within the console is not held", async ({
  page,
}) => {
  const url = test.info().project.use.baseURL ?? "http://127.0.0.1:4173";
  await page.context().addCookies([{ name: "krishiv_session", value: "s1", url }]);
  const stubs = await stubApi(page, MAY_CREATE_JOB);
  let tickets = 0;
  await page.route(
    (u) => u.pathname === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/tickets",
    (route: Route) => {
      tickets++;
      return route.fulfill({ status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "not found" } } });
    },
  );
  await page.goto("/w/acme/sql");
  await stubs.settled();
  const editor = page.getByRole("textbox", { name: "SQL statement" });
  await expect(saved(page)).not.toContainText("Couldn't save");
  await editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(" + 1");
  await expect.poll(() => tickets, { timeout: 5_000 }).toBe(1);
  await page.waitForTimeout(3_000);
  await expect(saved(page)).not.toContainText("Couldn't save");
  expect(tickets).toBe(1);
  await expect(saved(page)).toHaveText("Not saved");
  // The text is in this window only, so closing or refreshing it asks first (EX-P1).
  let dialogs = 0;
  page.on("dialog", (d) => {
    dialogs++;
    void d.dismiss();
  });
  await page.close({ runBeforeUnload: true });
  await expect.poll(() => dialogs).toBe(1);
  // A move within the console keeps the text: no "Not saved, so this tab stays", no leave prompt.
  dialogs = 0;
  await page.getByRole("navigation", { name: "Workspace" }).getByRole("link", { name: "Activity" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/activity$/);
  expect(dialogs).toBe(0);
  await page.goBack();
  await expect(editor).toContainText(" + 1");
});

test("an address with a line opens the file there, and another line of the open file moves to it", async ({ page }) => {
  const text = Array.from({ length: 80 }, (_, i) => `-- line ${i + 1}`).join("\n");
  const fs = await openEditor(page, "/w/acme/sql/a.sql?line=60", { "a.sql": { text, token: "t0" } });
  await expect(fs.editor).toBeFocused();
  await expect(page.locator(".cm-line", { hasText: /^-- line 60$/ })).toBeInViewport();
  await page.keyboard.insertText("here ");
  await expect(page.locator(".cm-line", { hasText: "here -- line 60" })).toBeVisible();
  // Written first: the move is held until then.
  await expect.poll(() => fs.puts.length, { timeout: 5_000 }).toBe(1);
  await followLink(page, "/w/acme/sql/a.sql?line=3");
  await expect(page.locator(".cm-line", { hasText: /^-- line 3$/ })).toBeInViewport();
  await page.keyboard.insertText("there ");
  await expect(page.locator(".cm-line", { hasText: "there -- line 3" })).toBeVisible();
  // Another change of the address leaves the cursor where the typing put it.
  await followLink(page, "/w/acme/sql/a.sql?line=3&from=search");
  await expect(page).toHaveURL(/from=search$/);
  // The router takes the focus on every move, and clears the selection last, after the address has changed. A click
  // would place the cursor itself.
  await expect.poll(() => page.evaluate(() => getSelection()?.rangeCount)).toBe(0);
  await fs.editor.focus();
  // The browser puts the caret on the first line; the editor moves it to the cursor it kept a moment later.
  await expect
    .poll(() =>
      fs.editor.evaluate((el) => {
        const root = el.getRootNode() as ShadowRoot & { getSelection(): Selection | null };
        return root.getSelection()?.anchorNode?.parentElement?.closest(".cm-line")?.textContent;
      }),
    )
    .toBe("there -- line 3");
  await page.keyboard.insertText("again ");
  await expect(page.locator(".cm-line", { hasText: "there again -- line 3" })).toBeVisible();
  // The same file stayed open: it was read once.
  expect(fs.reads).toHaveLength(1);
});

test("Schedule makes a job with the file's name and the text as typed, before it is written", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/q/late%20devices.sql", {
    "q/late devices.sql": { text: "SELECT 1", token: "t1" },
  });
  const jobs: Json[] = [];
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs", (route: Route) => {
    if (route.request().method() !== "POST") return route.fallback();
    jobs.push(route.request().postDataJSON() as Json);
    return route.fulfill({ status: 201, json: { id: "job_1", name: "late_devices" } });
  });
  await expect(saved(page)).toHaveText("Saved in My files");
  const write = fs.hold();
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(" + 1");
  await page.getByRole("toolbar", { name: "Query actions" }).getByRole("button", { name: "Schedule" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByRole("textbox", { name: "Name" })).toHaveValue("late_devices");
  await dialog.getByRole("radio", { name: "Only check" }).check();
  await dialog.getByRole("button", { name: "Schedule" }).click();
  await expect(dialog).toHaveCount(0);
  expect(jobs).toHaveLength(1);
  expect(jobs[0]?.name).toBe("late_devices");
  expect(JSON.stringify(jobs[0])).toContain("SELECT 1 + 1\\n");
  write();
  await expect.poll(() => fs.puts.map((p) => p.text)).toEqual(["SELECT 1 + 1"]);
});

test("the note on the file is announced: its live region is there before the text", async ({ page }) => {
  await openEditor(page, "/w/acme/sql/a.sql", { "a.sql": { text: "SELECT 1", token: "t1" } });
  await page.addInitScript(() => {
    // Every text a live region already held when it came into the page: a screen reader does not announce those.
    const silent: string[] = [];
    Object.assign(window, { silent });
    new MutationObserver((records) => {
      for (const node of records.flatMap((r) => [...r.addedNodes])) {
        if (!(node instanceof Element)) continue;
        for (const el of [node, ...node.querySelectorAll("*")])
          if (el.getAttribute("role") === "status" && el.textContent?.trim()) silent.push(el.textContent.trim());
      }
    }).observe(document, { childList: true, subtree: true });
  });
  await page.goto("/w/acme/jobs/new?file=a.sql");
  const note = page.getByRole("status").filter({ hasText: "The statement is a copy of a.sql." });
  await expect(note).toBeVisible();
  const silent = await page.evaluate(() => (window as unknown as { silent: string[] }).silent);
  expect(silent.filter((t) => t.includes("a.sql"))).toEqual([]);
});

test("a new job's file is read in the workspace the job is saved in, also when the name goes to another one", async ({
  page,
}) => {
  await openEditor(page, "/w/acme/sql/a.sql", {
    "a.sql": { text: "SELECT 1", token: "t1" },
    "b.sql": { text: "SELECT 2", token: "t2" },
  });
  await page.goto("/w/acme/jobs/new");
  await expect(page.getByLabel("Runs on")).toBeVisible();
  const [acme, beta] = WORKSPACES.items;
  let names = 0;
  await page.route(
    (url) => url.pathname === "/api/v1/org/workspaces",
    (route) => {
      names++;
      return route.fulfill({
        json: {
          items: [
            { ...acme, name: "acme-old" },
            { ...beta, name: "acme" },
          ],
        },
      });
    },
  );
  // The names are read anew once the person is back on the page.
  await page.clock.setFixedTime(new Date(Date.now() + 120_000));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await expect.poll(() => names).toBeGreaterThan(0);
  const ticket = page.waitForRequest((r) => r.method() === "POST" && r.url().endsWith("/tickets"));
  await followLink(page, "/w/acme/jobs/new?file=b.sql");
  expect(new URL((await ticket).url()).pathname).toBe(`/api/v1/w/${acme?.id}/tickets`);
});

test("a statement typed while the file is read stays, and is not called a copy of the file", async ({ page }) => {
  await openEditor(page, "/w/acme/sql/a.sql", { "a.sql": { text: "SELECT 1", token: "t1" } });
  let read = () => {};
  const held = new Promise<void>((done) => (read = done));
  await page.route("**/data/v1/acme/me.files/**", async (route) => {
    if (route.request().method() === "GET") await held;
    await route.fallback();
  });
  await page.goto("/w/acme/jobs/new?file=a.sql");
  await page.getByLabel("Statement 1").fill("SELECT 2");
  read();
  await expect(page.getByLabel("Statement 1")).toHaveValue("SELECT 2");
  await page.getByRole("main").getByRole("button", { name: "Settings", exact: true }).click();
  await expect(page.getByLabel("Name", { exact: true })).toHaveValue("a");
  await expect(page.getByText("The statement is a copy of a.sql.")).toHaveCount(0);
});

test("on a phone the file is read into the step on show, also when it comes late, and stays away once cleared", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await openEditor(page, "/w/acme/sql/a.sql", { "a.sql": { text: "SELECT 1", token: "t1" } });
  let read = () => {};
  const held = new Promise<void>((done) => (read = done));
  await page.route("**/data/v1/acme/me.files/**", async (route) => {
    if (route.request().method() === "GET") await held;
    await route.fallback();
  });
  await page.goto("/w/acme/jobs/new?file=a.sql");
  const statement = page.getByLabel("Statement 1");
  await expect(statement).toHaveValue("");
  // Back at the form while the file is still read, then into the step again.
  await page.goBack();
  await page.goForward();
  read();
  await expect(statement).toHaveValue("SELECT 1");
  await statement.fill("");
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(statement).toHaveValue("");
});

test("a new job whose file cannot be read says so and stays empty", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/a.sql", { "a.sql": { text: "SELECT 1", token: "t1" } });
  fs.failRead.add("a.sql");
  await page.goto("/w/acme/jobs/new?file=a.sql");
  await expect(page.getByRole("alert")).toContainText("a.sql could not be read");
  await expect(page.getByLabel("Statement 1")).toHaveValue("");
  await page.getByRole("main").getByRole("button", { name: "Settings", exact: true }).click();
  await expect(page.getByLabel("Name", { exact: true })).toHaveValue("");
});
