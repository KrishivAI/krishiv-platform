// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The SQL editor's saved queries and tabs (UI1-5b): an edit is written 2 s after the last keystroke with the version
// the query showed; a new query is written only by Save; a query saved by someone else since stops the saving until
// the person opens their version or saves theirs as a copy. Tabs hold the open queries, are remembered per workspace,
// and a closed one comes back.
import { expect, test, type Page, type Route } from "@playwright/test";
import { WS, type Json } from "./sql-page";
import { followLink, MAY_CREATE_JOB, ME, NOW, stubApi } from "./stubs";

/** Where the browser keeps the open queries: one key for each person and workspace. */
const TABS_KEY = `krishiv.sqlTabs.${ME.id}.acme`;

type Held = { sql: string; version: number };
type Write = { method: string; name: string; sql: string; ifMatch: string | undefined };

const query = (name: string, { sql, version }: Held, title = name): Json => ({
  id: `sqry_${name}`,
  name,
  title,
  version,
  created_at: NOW,
  updated_at: NOW,
  created_by: { id: ME.id, kind: "user", name: "Asha" },
  privileges: ["READ", "WRITE", "MANAGE"],
  document: { version: 1, title, sql },
});

/**
 * The workspace's saved queries, held in `held` (name → text and version). Every read of one lands in `reads`, every
 * write in `writes`; `refuse` makes the writes of a name answer 412, `fail` 503, `failRead` its reads 503; `slow.ms`
 * holds every write's answer that long; `hold()` holds every write's answer until the function it returns is called.
 */
async function savedQueries(page: Page, held: Record<string, Held>) {
  const reads: string[] = [];
  const writes: Write[] = [];
  const titles: Record<string, string> = {};
  const refuse = new Set<string>();
  const fail = new Set<string>();
  const failRead = new Set<string>();
  const slow = { ms: 0 };
  let waits: Promise<void> | undefined;
  const hold = (): (() => void) => {
    let release = () => {};
    waits = new Promise<void>((r) => (release = r));
    return () => {
      waits = undefined;
      release();
    };
  };
  const list = `${WS}/saved-queries`;
  const down = { status: 503, json: { error: { code: "UNAVAILABLE", message: "down" } } };
  await page.route(
    (url) => url.pathname.startsWith(list),
    async (route: Route) => {
      const req = route.request();
      const path = new URL(req.url()).pathname;
      const at = decodeURIComponent(path.slice(list.length + 1)).replace(/^sqry_/, "");
      if (req.method() === "GET") {
        if (path === list)
          return route.fulfill({ json: { items: Object.entries(held).map(([n, q]) => query(n, q, titles[n])) } });
        reads.push(at);
        if (failRead.has(at)) return route.fulfill(down);
        const one = held[at];
        if (!one)
          return route.fulfill({ status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "gone" } } });
        return route.fulfill({ json: query(at, one, titles[at]), headers: { ETag: `"${one.version}"` } });
      }
      const body = req.postDataJSON() as { name?: string; document: { title: string; sql: string } };
      const name = req.method() === "POST" ? String(body.name) : at;
      const { sql, title } = body.document;
      const ifMatch = (await req.allHeaders())["if-match"];
      writes.push({ method: req.method(), name, sql, ifMatch });
      if (slow.ms) await new Promise((r) => setTimeout(r, slow.ms));
      if (waits) await waits;
      if (fail.has(name)) return route.fulfill(down);
      const before = held[name]?.version ?? 0;
      if (refuse.has(name) || (req.method() === "PATCH" && ifMatch !== `"${before}"`))
        return route.fulfill({ status: 412, json: { error: { code: "precondition_failed", message: "changed" } } });
      const next = { sql, version: before + 1 };
      held[name] = next;
      titles[name] = title;
      return route.fulfill({ status: req.method() === "POST" ? 201 : 200, json: query(name, next, title) });
    },
  );
  return { held, reads, writes, refuse, fail, failRead, slow, hold };
}

async function openEditor(page: Page, path: string, held: Record<string, Held> = {}) {
  const stubs = await stubApi(page, MAY_CREATE_JOB);
  const fs = await savedQueries(page, held);
  await page.goto(path);
  await stubs.settled();
  const editor = page.getByRole("textbox", { name: "SQL statement" });
  await expect(editor).toBeVisible();
  return { ...fs, editor };
}

/** The address of a saved query, as the page shows it. */
const at = (name: string) => new RegExp(`/w/acme/sql/query(:|%3A)${name}$`);
const first = (sql: string): Held => ({ sql, version: 1 });

const tablist = (page: Page) => page.getByRole("tablist", { name: "Open queries" });
const heading = (page: Page) => page.getByRole("heading", { level: 1 });
const tabNames = (page: Page) => tablist(page).getByRole("tab").locator(".nm");
const saved = (page: Page) => page.locator(".sqlx-saved");

test("an edit is saved 2 s after the last keystroke, over the version the query showed", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/query:late_devices", {
    late_devices: { sql: "SELECT region FROM samples.fleet.devices", version: 4 },
  });
  await expect(fs.editor).toContainText("SELECT region FROM samples.fleet.devices");
  await expect(saved(page)).toHaveText("Saved");
  await expect(heading(page)).toHaveText("late_devices");

  // The browser's clock stands still from the keystroke on: the 2 s are counted from the edit, not from when the
  // test saw it.
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.clock.pauseAt(await page.evaluate(() => Date.now() + 1));
  await page.keyboard.insertText(" LIMIT 5");
  await expect(saved(page)).toHaveText("Not saved");
  await page.clock.runFor(1_999);
  await page.waitForTimeout(200);
  expect(fs.writes).toHaveLength(0);
  await page.clock.runFor(1);
  await expect.poll(() => fs.writes.length).toBe(1);
  await page.clock.resume();
  expect(fs.writes[0]).toEqual({
    method: "PATCH",
    name: "late_devices",
    sql: "SELECT region FROM samples.fleet.devices LIMIT 5",
    ifMatch: '"4"',
  });
  await expect(saved(page)).toHaveText("Saved");

  // The next write sends the version the last one answered.
  await page.keyboard.insertText(";");
  await expect.poll(() => fs.writes.length, { timeout: 5_000 }).toBe(2);
  expect(fs.writes[1]?.ifMatch).toBe('"5"');
});

test("a new query is never written by itself, asks before a refresh, and stays while the person moves about", async ({
  page,
}) => {
  const fs = await openEditor(page, "/w/acme/sql", { a: first("SELECT 'a'") });
  await expect(heading(page)).toHaveText("New query");
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.insertText("SELECT 42");
  await page.waitForTimeout(2_500);
  expect(fs.writes).toEqual([]);
  await expect(saved(page)).toHaveText("Not saved");
  // The text is in this window only, so closing or refreshing it asks first (EX-P1).
  let dialogs = 0;
  page.on("dialog", (d) => {
    dialogs++;
    void d.dismiss();
  });
  await page.close({ runBeforeUnload: true });
  await expect.poll(() => dialogs).toBe(1);
  // A move within the console keeps the text and is not held.
  await followLink(page, "/w/acme/sql/query:a");
  await expect(fs.editor).toContainText("SELECT 'a'");
  await tablist(page).getByRole("tab", { name: "New query" }).click();
  await expect(fs.editor).toContainText("SELECT 42");
  await page.getByRole("navigation", { name: "Workspace" }).getByRole("link", { name: "Activity" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/activity$/);
  await page.goBack();
  await expect(fs.editor).toContainText("SELECT 42");
  expect(dialogs).toBe(1);
  expect(fs.writes).toEqual([]);
});

test("a table's Query opens a new query with the table, past the remembered tab", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/query:a", { a: first("SELECT 0") });
  await expect(fs.editor).toContainText("SELECT 0");
  await page.goto("/w/acme/sql?from=main.sales.order");
  await expect(page).toHaveURL(/\/w\/acme\/sql\/?$/);
  await expect(tabNames(page)).toHaveText(["a", "New query"]);
  await expect(heading(page)).toHaveText("New query");
  await expect(fs.editor).toContainText("FROM main.sales.`order`");
  await expect(fs.editor).not.toContainText("current_date");
  expect(fs.writes).toEqual([]);
});

test("a query saved as a copy leaves the new query's unsaved text alone", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql", { late: first("SELECT 1") });
  await fs.editor.click();
  await page.keyboard.insertText("SELECT 'draft'");
  await followLink(page, "/w/acme/sql/query:late");
  await expect(fs.editor).toContainText("SELECT 1");
  fs.refuse.add("late");
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(" + 1");
  const alert = page.getByRole("alert").filter({ hasText: "Changed since you opened it" });
  await alert.getByRole("button", { name: "Save mine as a copy" }).click();
  await expect(page).toHaveURL(at("late_copy"));
  await followLink(page, "/w/acme/sql");
  await expect(fs.editor).toContainText("SELECT 'draft'");
});

test("a query saved by someone else since stops the saving; Save mine as a copy keeps both", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/query:late", { late: first("SELECT 1") });
  await expect(saved(page)).toHaveText("Saved");
  fs.refuse.add("late");
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(" + 1");
  const alert = page.getByRole("alert").filter({ hasText: "Changed since you opened it" });
  await expect(alert).toBeVisible({ timeout: 5_000 });
  await expect(alert).toContainText("Someone saved late after you opened it.");

  // Nothing is retried blindly.
  await page.keyboard.insertText(" + 2");
  await page.waitForTimeout(2_500);
  expect(fs.writes).toHaveLength(1);

  await alert.getByRole("button", { name: "Save mine as a copy" }).click();
  await expect(page).toHaveURL(at("late_copy"));
  expect(fs.writes[1]).toMatchObject({ method: "POST", name: "late_copy", sql: "SELECT 1 + 1 + 2" });
  await expect(heading(page)).toHaveText("late (copy)");
  await expect(alert).toBeHidden();
  await expect(saved(page)).toHaveText("Saved");
});

test("Open their version replaces the text with the stored one and saving goes on from its version", async ({
  page,
}) => {
  const held: Record<string, Held> = { late: first("SELECT 1") };
  const fs = await openEditor(page, "/w/acme/sql/query:late", held);
  await expect(saved(page)).toHaveText("Saved");
  held.late = { sql: "SELECT 'theirs'", version: 9 }; // someone else saves
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(" + 1");
  const alert = page.getByRole("alert").filter({ hasText: "Changed since you opened it" });
  await expect(alert).toBeVisible({ timeout: 5_000 });
  await alert.getByRole("button", { name: "Open their version" }).click();
  await expect(fs.editor).toContainText("SELECT 'theirs'");
  await expect(alert).toBeHidden();
  await expect(saved(page)).toHaveText("Saved");
  await expect(fs.editor).toBeFocused(); // the button is gone; the focus goes back to the text
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(";");
  await expect.poll(() => fs.writes.length, { timeout: 5_000 }).toBe(2);
  expect(fs.writes[1]).toMatchObject({ name: "late", sql: "SELECT 'theirs';" });
  expect(fs.writes[1]?.ifMatch).toBe('"9"');
});

test("a query whose text is not written keeps its tab: it moves on once a save goes through, or on Leave without saving", async ({
  page,
}) => {
  const fs = await openEditor(page, "/w/acme/sql/query:b", {
    a: first("SELECT 1"),
    b: first("SELECT 'b'"),
  });
  await page.goto("/w/acme/sql/query:a");
  await expect(saved(page)).toHaveText("Saved");
  const stuck = page.getByRole("alert").filter({ hasText: "Not saved, so this tab stays" });

  // A failed save: the move is refused and says why; the typing stays in the editor.
  fs.fail.add("a");
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(" + 1");
  await expect(saved(page)).toContainText("Couldn't save", { timeout: 5_000 });
  await tablist(page).getByRole("tab", { name: "b" }).click();
  await expect(stuck).toBeVisible();
  await expect(stuck).toContainText("Your changes to a are not saved.");
  await expect(page).toHaveURL(at("a"));
  await expect(fs.editor).toContainText("SELECT 1 + 1");

  // Once a write goes through, the move does too, and the query holds the typing.
  fs.fail.delete("a");
  await saved(page).getByRole("button", { name: "Save again" }).click();
  await expect(stuck).toBeHidden();
  await tablist(page).getByRole("tab", { name: "b" }).click();
  await expect(page).toHaveURL(at("b"));
  await tablist(page).getByRole("tab", { name: "a" }).click();
  await expect(fs.editor).toContainText("SELECT 1 + 1");

  // Typing then a move at once: the move waits for the write, then goes.
  await expect(saved(page)).toHaveText("Saved");
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(" + 2");
  await tablist(page).getByRole("tab", { name: "b" }).click();
  await expect(page).toHaveURL(at("b"));
  expect(fs.writes.at(-1)).toMatchObject({ name: "a", sql: "SELECT 1 + 1 + 2" });

  // A conflict holds the tab as well; Leave without saving goes.
  await tablist(page).getByRole("tab", { name: "a" }).click();
  // "Saved" alone may still be b's: a's text says it is open (the editor is read-only until then).
  await expect(fs.editor).toContainText("SELECT 1 + 1 + 2");
  await expect(saved(page)).toHaveText("Saved");
  fs.refuse.add("a");
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(" + 3");
  await expect(page.getByRole("alert").filter({ hasText: "Changed since you opened it" })).toBeVisible({
    timeout: 5_000,
  });
  await tablist(page).getByRole("tab", { name: "b" }).click();
  await expect(stuck).toBeVisible();
  await expect(page).toHaveURL(at("a"));
  await stuck.getByRole("button", { name: "Leave without saving" }).click();
  await expect(page).toHaveURL(at("b"));
  await expect(fs.editor).toContainText("SELECT 'b'");
});

test("a query that is not there says so and offers a new query", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/query:gone");
  await expect(page.getByText("This query is not there")).toBeVisible();
  await expect(fs.editor).toHaveAttribute("aria-readonly", "true");
  await page.getByRole("main").getByRole("link", { name: "New query" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql$/);
  await expect(page.getByText("This query is not there")).toBeHidden();
  await expect(heading(page)).toHaveText("New query");
});

test("the old address of a file shows no text of the query that was open, and that one stays as it was", async ({
  page,
}) => {
  const fs = await openEditor(page, "/w/acme/sql/query:a", { a: first("SELECT 'a'") });
  await expect(fs.editor).toContainText("SELECT 'a'");
  await followLink(page, "/w/acme/sql/old.sql");
  await expect(page.getByText("This query is not there")).toBeVisible();
  await expect(fs.editor).not.toContainText("SELECT");
  await page.goBack();
  await expect(page).toHaveURL(at("a"));
  await expect(fs.editor).toContainText("SELECT 'a'");
  expect(fs.held.a).toEqual(first("SELECT 'a'"));
  expect(fs.writes).toEqual([]);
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
  ["missing", "/w/acme/sql/query:gone", () => {}],
  ["failed to open", "/w/acme/sql/query:down", (fs: { failRead: Set<string> }) => fs.failRead.add("down")],
] as const) {
  test(`a query that is ${what} cannot be run: the button is off and Ctrl Enter sends nothing`, async ({ page }) => {
    const posts = statementPosts(page);
    const fs = await openEditor(page, "/w/acme/sql/query:a", {
      a: first("SELECT 'a'"),
      down: first("SELECT 'down'"),
    });
    await expect(fs.editor).toContainText("SELECT 'a'");
    setup(fs);
    await page.goto(url);
    await expect(fs.editor).toHaveAttribute("aria-readonly", "true");
    if (what === "missing") await expect(page.getByText("This query is not there")).toBeVisible();
    else await expect(page.getByRole("alert")).toBeVisible({ timeout: 10_000 });
    await expect(page.getByRole("button", { name: "Run", exact: true })).toBeDisabled();
    await fs.editor.click();
    await page.keyboard.press("ControlOrMeta+Enter");
    await page.waitForTimeout(300);
    expect(posts).toEqual([]);
  });
}

test("undo starts over when another query opens: Ctrl Z in b leaves b's text", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/query:b", {
    a: first("SELECT 1"),
    b: first("SELECT 'b'"),
  });
  await page.goto("/w/acme/sql/query:a");
  await expect(saved(page)).toHaveText("Saved");
  // Deleting at the end: undoing it inserts at the end, a place the next query's text also has.
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.press("Backspace");
  await page.keyboard.press("Backspace");
  await expect(fs.editor).toHaveText("SELECT");
  await tablist(page).getByRole("tab", { name: "b" }).click();
  await expect(page).toHaveURL(at("b"), { timeout: 5_000 });
  await expect(fs.editor).toHaveText("SELECT 'b'");
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+z");
  await page.waitForTimeout(200);
  await expect(fs.editor).toHaveText("SELECT 'b'");
});

test("leaving the console with typing not yet saved asks first", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/query:late", { late: first("SELECT 1") });
  await expect(saved(page)).toHaveText("Saved");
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
  const fs = await openEditor(page, "/w/acme/sql/query:late", { late: first("SELECT 1") });
  await expect(saved(page)).toHaveText("Saved");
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

test("query tabs: each opened query gets a tab, a close goes to the neighbour, and the closed tab comes back", async ({
  page,
}) => {
  const fs = await openEditor(page, "/w/acme/sql/query:a", {
    a: first("SELECT 'a'"),
    b: first("SELECT 'b'"),
    c: first("SELECT 'c'"),
  });
  await expect(fs.editor).toContainText("SELECT 'a'");
  await page.goto("/w/acme/sql/query:b");
  await expect(fs.editor).toContainText("SELECT 'b'");
  await page.goto("/w/acme/sql/query:c");
  await expect(fs.editor).toContainText("SELECT 'c'");
  await expect(tabNames(page)).toHaveText(["a", "b", "c"]);
  await expect(heading(page)).toHaveText("c");

  // A click opens the tab's query; the address follows.
  await tablist(page).getByRole("tab", { name: "a" }).click();
  await expect(page).toHaveURL(at("a"));
  await expect(fs.editor).toContainText("SELECT 'a'");

  // Closing the open tab goes to its right neighbour; no reopen until something was closed.
  await expect(page.getByRole("button", { name: "Reopen closed tab" })).toBeHidden();
  await tablist(page).getByRole("tab", { name: "a" }).locator(".x").click();
  await expect(page).toHaveURL(at("b"));
  await expect(tabNames(page)).toHaveText(["b", "c"]);
  await expect(fs.editor).toContainText("SELECT 'b'");

  // Closing another tab keeps the open one.
  await tablist(page).getByRole("tab", { name: "c" }).locator(".x").click();
  await expect(tablist(page)).toBeHidden(); // one open query is named by the heading alone
  await expect(heading(page)).toHaveText("b");
  await expect(page).toHaveURL(at("b"));

  // The newest closed tab comes back first: Alt Shift T, also with one query open, then the button.
  await page.keyboard.press("Alt+Shift+T");
  await expect(page).toHaveURL(at("c"));
  await expect(fs.editor).toContainText("SELECT 'c'");
  await page.getByRole("button", { name: "Reopen closed tab" }).click();
  await expect(page).toHaveURL(at("a"));
  await expect(tabNames(page)).toHaveText(["b", "c", "a"]);
  await expect(page.getByRole("button", { name: "Reopen closed tab" })).toBeHidden();

  // Closing the last tab leaves a new query.
  for (const name of ["b", "c"]) await tablist(page).getByRole("tab", { name }).locator(".x").click();
  await expect(tablist(page)).toBeHidden();
  await expect(heading(page)).toHaveText("a");
  expect(fs.writes).toEqual([]); // nothing was typed, so nothing was written
});

test("query tabs: the keyboard moves between tabs, Enter opens one and Delete closes it", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/query:a", {
    a: first("SELECT 'a'"),
    b: first("SELECT 'b'"),
  });
  await expect(fs.editor).toContainText("SELECT 'a'");
  await page.goto("/w/acme/sql/query:b");
  await expect(fs.editor).toContainText("SELECT 'b'");
  const tab = (name: string) => tablist(page).getByRole("tab", { name });
  await expect(tab("b")).toHaveAttribute("tabindex", "0");
  await expect(tab("a")).toHaveAttribute("tabindex", "-1");

  await tab("b").focus();
  await page.keyboard.press("ArrowRight"); // wraps to the first
  await expect(tab("a")).toBeFocused();
  await expect(page).toHaveURL(at("b")); // moving the focus opens nothing
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(at("a"));
  await expect(fs.editor).toContainText("SELECT 'a'");

  await tab("a").focus();
  await page.keyboard.press("Delete");
  await expect(page).toHaveURL(at("b"));
  // One open query is named by the heading alone, so the focus goes to its text.
  await expect(tablist(page)).toBeHidden();
  await expect(heading(page)).toHaveText("b");
  await expect(fs.editor).toBeFocused();
});

test("query tabs are there after a reload, and the bare address opens the one that showed", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/query:a", { a: first("SELECT 'a'"), b: first("SELECT 'b'") });
  await expect(fs.editor).toContainText("SELECT 'a'");
  await followLink(page, "/w/acme/sql/query:b");
  await expect(fs.editor).toContainText("SELECT 'b'");
  // The list and the tab that showed are remembered (keys only); the editor's bare address opens that tab.
  const stored = await page.evaluate((key) => localStorage.getItem(key), TABS_KEY);
  expect(JSON.parse(stored ?? "null")).toEqual({ tabs: ["query:a", "query:b"], active: "query:b" });
  await page.goto("/w/acme/sql");
  await expect(page).toHaveURL(at("b"));
  await expect(fs.editor).toContainText("SELECT 'b'");
  await expect(tabNames(page)).toHaveText(["a", "b"]);
});

test("a held move whose write is slow says so, then goes once the write is through", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/query:b", {
    a: first("SELECT 1"),
    b: first("SELECT 'b'"),
  });
  await page.goto("/w/acme/sql/query:a");
  await expect(saved(page)).toHaveText("Saved");
  fs.slow.ms = 3_000;
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(" + 1");
  await tablist(page).getByRole("tab", { name: "b" }).click();
  const slow = page.getByRole("alert").filter({ hasText: "Still saving, so this tab stays" });
  await expect(slow).toBeVisible({ timeout: 2_500 });
  await expect(page).toHaveURL(at("a"));
  await expect(page).toHaveURL(at("b"), { timeout: 5_000 });
  await expect(slow).toBeHidden();
  expect(fs.writes.map((w) => w.sql)).toEqual(["SELECT 1 + 1"]);
});

test("Back held by a write on its way goes back once written, and Forward still leads to the query", async ({
  page,
}) => {
  const fs = await openEditor(page, "/w/acme/sql/query:b", {
    a: first("SELECT 1"),
    b: first("SELECT 'b'"),
  });
  await page.goto("/w/acme/sql/query:a");
  await tablist(page).getByRole("tab", { name: "b" }).click();
  await expect(page).toHaveURL(at("b"));
  // "Saved" alone may still be a's: b's text says it is open (the editor is read-only until then).
  await expect(fs.editor).toContainText("SELECT 'b'");
  await expect(saved(page)).toHaveText("Saved");
  fs.slow.ms = 2_000;
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(" + 1");
  // The edit is in the editor before Back: a tab click is page input, queued behind the typing, but `goBack` goes
  // through the browser and can reach the page first, and Back with nothing typed yet is not held (nightly
  // 2026-12-09, loaded runner: no write at all).
  await expect(fs.editor).toContainText("SELECT 'b' + 1");
  await page.goBack();
  // A held Back still shows a's address for a moment (the browser moved; Kit puts b back), so the address
  // alone passes before anything is written (no write yet, the tab still on b). The
  // write starts, the address is b's while it is on its way, and only then does Back go through.
  await expect.poll(() => fs.writes.map((w) => w.sql)).toEqual(["SELECT 'b' + 1"]);
  await expect(page).toHaveURL(at("b"));
  await expect(saved(page)).toHaveText("Saving…");
  await expect(page).toHaveURL(at("a"), { timeout: 5_000 });
  expect(fs.writes.map((w) => w.sql)).toEqual(["SELECT 'b' + 1"]);
  // The replay went back through history: b is still ahead, not a new entry behind.
  await page.goForward();
  await expect(page).toHaveURL(at("b"));
  await expect(fs.editor).toContainText("SELECT 'b' + 1");
});

test("closing a conflicted tab holds it; Leave without saving closes it and writes nothing", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/query:b", {
    a: first("SELECT 1"),
    b: first("SELECT 'b'"),
  });
  await page.goto("/w/acme/sql/query:a");
  await expect(saved(page)).toHaveText("Saved");
  fs.refuse.add("a");
  await fs.editor.click();
  await page.keyboard.press("ControlOrMeta+End");
  await page.keyboard.insertText(" + 3");
  await expect(page.getByRole("alert").filter({ hasText: "Changed since you opened it" })).toBeVisible({
    timeout: 5_000,
  });
  const writes = fs.writes.length;
  await tablist(page).getByRole("tab", { name: "a" }).getByTitle("Close a").click();
  const stuck = page.getByRole("alert").filter({ hasText: "Not saved, so this tab stays" });
  await expect(stuck).toBeVisible();
  await expect(tabNames(page)).toContainText(["a"]);
  await stuck.getByRole("button", { name: "Leave without saving" }).click();
  await expect(page).toHaveURL(at("b"));
  await expect(tablist(page)).toBeHidden();
  await expect(heading(page)).toHaveText("b");
  await page.waitForTimeout(2_500);
  expect(fs.writes.length).toBe(writes);
});

test("an address with a line opens the query there, and another line of the open one moves to it", async ({ page }) => {
  const text = Array.from({ length: 80 }, (_, i) => `-- line ${i + 1}`).join("\n");
  const fs = await openEditor(page, "/w/acme/sql/query:a?line=60", { a: first(text) });
  await expect(fs.editor).toBeFocused();
  await expect(page.locator(".cm-line", { hasText: /^-- line 60$/ })).toBeInViewport();
  await page.keyboard.insertText("here ");
  await expect(page.locator(".cm-line", { hasText: "here -- line 60" })).toBeVisible();
  // Written first: the move is held until then.
  await expect.poll(() => fs.writes.length, { timeout: 5_000 }).toBe(1);
  await followLink(page, "/w/acme/sql/query:a?line=3");
  await expect(page.locator(".cm-line", { hasText: /^-- line 3$/ })).toBeInViewport();
  await page.keyboard.insertText("there ");
  await expect(page.locator(".cm-line", { hasText: "there -- line 3" })).toBeVisible();
  // Another change of the address leaves the cursor where the typing put it.
  await followLink(page, "/w/acme/sql/query:a?line=3&from=search");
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
  // The same query stayed open: it was read once.
  expect(fs.reads).toHaveLength(1);
});

test("Schedule makes a job with the query's name and the text as typed, before it is written", async ({ page }) => {
  const fs = await openEditor(page, "/w/acme/sql/query:late_devices", {
    late_devices: first("SELECT 1"),
  });
  const jobs: Json[] = [];
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs", (route: Route) => {
    if (route.request().method() !== "POST") return route.fallback();
    jobs.push(route.request().postDataJSON() as Json);
    return route.fulfill({ status: 201, json: { id: "job_1", name: "late_devices" } });
  });
  await expect(saved(page)).toHaveText("Saved");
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
  await expect.poll(() => fs.writes.map((w) => w.sql)).toEqual(["SELECT 1 + 1"]);
});
