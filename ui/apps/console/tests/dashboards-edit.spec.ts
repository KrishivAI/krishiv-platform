// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// DB2-2: the dashboard editor: make one, add panels, place them with the keys and the pointer, filters, undo, and a save
// that is refused, late or against somebody else's.
import { expect, test, type Page } from "@playwright/test";
import { NOT_LOADED, refuseNewChunks } from "./chunks";
import { ALL_RIGHTS, DOCUMENT, editPage, LATE, MEERA, SALES, SALES_PAGE, WS } from "./dashboards-stubs";
import { COMPUTES, followLink, ME, NOW, stubApi, WORKSPACES, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const ONE = `${WS}/dashboards/${SALES}`;
type Doc = {
  title: string;
  variables: { name: string; label: string; kind: object }[];
  panels: { id: string; title: string; grid: object; source: object; viz: object }[];
};

async function open(page: Page, overrides: Overrides = editPage(), path = `${SALES_PAGE}/edit`) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  const saves = () =>
    stubs.sent
      .filter((s) => s.path === ONE && s.request.method() === "PATCH")
      .map((s) => ({
        match: s.request.headers()["if-match"],
        document: (s.request.postDataJSON() as { document: Doc }).document,
      }));
  return { stubs, saves };
}
/** The object as the server holds it, at a version. */
const held = (version: number, document: object) => ({
  id: SALES,
  name: "sales",
  created_by: MEERA,
  created_at: NOW,
  updated_at: NOW,
  version,
  privileges: ALL_RIGHTS,
  document,
});
const handle = (page: Page, title: string) => page.getByRole("button", { name: `Move or edit: ${title}`, exact: true });
const save = (page: Page) => page.getByRole("button", { name: "Save", exact: true });
const settings = (page: Page) => page.getByRole("complementary", { name: "Dashboard settings" });
const panel = (page: Page) => page.getByRole("complementary", { name: "Chart settings" });

test("a new dashboard asks for its name only, takes the next free one, and opens ready to be arranged", async ({
  page,
}) => {
  const overrides = editPage({ title: "Weekly sales", panels: [], variables: [] });
  const create = `POST ${WS}/dashboards`;
  const { stubs } = await open(page, overrides, "/w/acme/dashboards");
  // The server holds `weekly_sales` already.
  await page.route(`**${WS}/dashboards`, (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    const { name, document } = route.request().postDataJSON() as { name: string; document: object };
    overrides[create] =
      name === "weekly_sales"
        ? { status: 409, json: { error: { code: "CONFLICT", class: "KRISHIV_OBJECT_NAME_TAKEN", message: "in use" } } }
        : { status: 201, json: { ...held(1, document), name } };
    return route.fallback();
  });
  await page.getByRole("main").getByRole("button", { name: "New", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "New dashboard" });
  await fitsEverywhere(page, dialog, { modal: true });
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(dialog.getByRole("alert")).toHaveText("Give it a name.");
  await dialog.getByLabel("Name").fill("Weekly sales");
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(page).toHaveURL(`${SALES_PAGE}?change=1`);
  await expect(page.getByRole("heading", { level: 1, name: "Weekly sales" })).toBeVisible();
  await expect(page.getByRole("button", { name: "New chart from a query" })).toBeVisible();
  const sent = stubs.sent.filter((s) => s.path === `${WS}/dashboards` && s.request.method() === "POST");
  expect(sent.map((s) => (s.request.postDataJSON() as { name: string }).name)).toEqual([
    "weekly_sales",
    "weekly_sales_2",
  ]);
  expect(sent.at(-1)?.request.headers()["idempotency-key"]).toMatch(/^[0-9a-f-]{36}$/);
  expect(sent.at(-1)?.request.postDataJSON()).toMatchObject({
    document: { version: 1, title: "Weekly sales", panels: [] },
  });
});

test("the change mode has a link to the editor, and Done goes back", async ({ page }) => {
  await open(page, editPage(), SALES_PAGE);
  await page.getByRole("link", { name: "Change", exact: true }).click();
  await page.getByRole("link", { name: "Filters, SQL and compute" }).click();
  await expect(page.getByRole("heading", { level: 1, name: "Edit Sales" })).toBeVisible();
  await expect(save(page)).toBeDisabled();
  await page.getByRole("link", { name: "Done" }).click();
  await expect(page).toHaveURL(SALES_PAGE);
});

test("a reader gets no way into the editor, and its address says why", async ({ page }) => {
  const reader = editPage();
  reader[`GET ${ONE}`] = { json: { ...held(3, DOCUMENT), privileges: ["READ"] } };
  await open(page, reader, SALES_PAGE);
  await expect(page.getByRole("heading", { level: 1, name: "Sales" })).toBeVisible();
  await expect(page.getByRole("link", { name: "Change", exact: true })).toHaveCount(0);
  await page.goto(`${SALES_PAGE}/edit`);
  await expect(page.getByText("You cannot change this dashboard")).toBeVisible();
  await expect(save(page)).toHaveCount(0);
  await page.getByRole("link", { name: "Open the dashboard" }).click();
  await expect(page).toHaveURL(SALES_PAGE);
});

test("a panel from a saved query shows its rows before the save, and the save sends the version read", async ({
  page,
}) => {
  const overrides = editPage();
  const { stubs, saves } = await open(page, overrides);
  await settings(page).getByRole("button", { name: "Add a chart" }).click();
  await expect(panel(page).getByLabel("Title")).toBeFocused();
  await panel(page).getByLabel("Title").fill("Who waits");
  await panel(page).getByRole("combobox", { name: "Saved query" }).selectOption("late_orders_by_customer");
  await panel(page).getByRole("button", { name: "Run", exact: true }).click();
  const made = page.getByRole("region", { name: "Who waits", exact: true });
  await expect(made.getByText("Lindqvist AB")).toBeVisible();
  const ran = stubs.sent.find((s) => s.path === `${WS}/statements` && s.request.method() === "POST");
  expect(ran?.request.postDataJSON()).toMatchObject({ text: "SELECT * FROM late", compute: "bi" });
  await expect(page.getByText("Not saved", { exact: true })).toBeVisible();

  // The server answers with what it stored.
  await page.route(`**${ONE}`, async (route) => {
    if (route.request().method() !== "PATCH") return route.fallback();
    const { document } = route.request().postDataJSON() as { document: object };
    overrides[`PATCH ${ONE}`] = { json: held(4, document) };
    overrides[`GET ${ONE}`] = { json: held(4, document) };
    return route.fallback();
  });
  await save(page).click();
  await expect(page.getByText("Saved", { exact: true })).toBeVisible();
  await expect(save(page)).toBeDisabled();
  const [first] = saves();
  expect(first?.match).toMatch(/^"?3"?$/);
  expect(first?.document.panels).toHaveLength(DOCUMENT.panels.length + 1);
  expect(first?.document.panels.at(-1)).toMatchObject({
    title: "Who waits",
    source: { type: "saved_query", name: "late_orders_by_customer" },
    viz: { type: "table" },
  });
});

test("another saved query that has not run offers no columns of the one before", async ({ page }) => {
  await open(page);
  await settings(page).getByRole("button", { name: "Add a chart" }).click();
  const query = panel(page).getByRole("combobox", { name: "Saved query" });
  const across = (role: "combobox" | "textbox") => panel(page).getByRole(role, { name: "Across", exact: true });
  const form = (name: string) => panel(page).getByRole("button", { name, exact: true });
  await query.selectOption("late_orders_by_customer");
  await form("Run").click();
  await form("Bars").click();
  await expect(across("combobox")).toHaveValue("customer");
  await query.selectOption("shops");
  await expect(across("textbox")).toHaveValue("");
  await form("Table").click();
  await form("Bars").click();
  await expect(across("textbox")).toHaveValue("");
  // The first one has run: its columns are there at once. As SQL of the chart they stay while it is edited.
  await query.selectOption("late_orders_by_customer");
  await expect(across("combobox")).toBeVisible();
  await form("SQL").click();
  await panel(page).getByRole("textbox", { name: "SQL" }).fill("SELECT customer FROM late");
  await expect(across("combobox")).toBeVisible();
});

test("the arrows move a panel and Shift sizes it; Escape puts it back, Undo takes one step", async ({ page }) => {
  const { saves } = await open(page);
  const late = handle(page, "Late orders");
  await late.focus();
  await page.keyboard.press("ArrowDown");
  await expect(page.getByText("Late orders: column 1, row 9, 8 wide, 5 high")).toBeAttached();
  await page.keyboard.press("Shift+ArrowLeft");
  await expect(page.getByText("Late orders: column 1, row 9, 7 wide, 5 high")).toBeAttached();
  await page.keyboard.press("Escape");
  await expect(save(page)).toBeDisabled();

  await page.keyboard.press("Shift+ArrowLeft");
  await page.keyboard.press("Shift+ArrowLeft");
  await handle(page, "Orders").focus();
  await expect(save(page)).toBeEnabled();
  await save(page).click();
  await expect.poll(() => saves().length).toBe(1);
  expect(saves()[0]?.document.panels.find((p) => p.id === "late")?.grid).toEqual({ x: 0, y: 7, w: 6, h: 5 });
});

test("Undo goes back over a move in one step", async ({ page }) => {
  await open(page);
  await handle(page, "Late orders").focus();
  await page.keyboard.press("Shift+ArrowLeft");
  await page.keyboard.press("Shift+ArrowLeft");
  await page.getByRole("button", { name: "Undo" }).click();
  await expect(save(page)).toBeDisabled();
  await expect(page.getByRole("button", { name: "Undo" })).toBeDisabled();
});

test("the pointer drags a panel to a place, and the others make room", async ({ page }) => {
  const { saves } = await open(page);
  const from = await handle(page, "Orders").boundingBox();
  const target = await page.getByRole("region", { name: "Revenue", exact: true }).boundingBox();
  const own = await page.getByRole("region", { name: "Orders", exact: true }).boundingBox();
  if (!from || !target || !own) throw new Error("a panel is not on the page");
  const x = from.x + from.width / 2;
  const y = from.y + from.height / 2;
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x + 20, y, { steps: 3 });
  await page.mouse.move(x + target.x - own.x, y, { steps: 6 });
  await page.mouse.up();
  await save(page).click();
  await expect.poll(() => saves().length).toBe(1);
  const at = (id: string) => saves()[0]?.document.panels.find((p) => p.id === id)?.grid as { x: number; y: number };
  expect(at("orders")).toMatchObject({ x: 3, y: 0 });
  expect(at("revenue").y).toBeGreaterThan(0);
});

test("what is missing is listed, and leads to its field", async ({ page }) => {
  const { saves } = await open(page);
  await settings(page).getByRole("button", { name: "Add a chart" }).click();
  await panel(page).getByLabel("Title").fill("Empty one");
  await panel(page).getByRole("button", { name: "Dashboard settings" }).click();
  await settings(page).getByLabel("Title", { exact: true }).fill("");
  await save(page).click();
  const list = page.getByRole("alert").filter({ hasText: "Not saved yet. First:" });
  await list.getByRole("button", { name: /give the dashboard a title/ }).click();
  await expect(settings(page).getByLabel("Title", { exact: true })).toBeFocused();
  await list.getByRole("button", { name: "Empty one: choose a saved query" }).click();
  await expect(panel(page).getByLabel("Title")).toHaveValue("Empty one");
  expect(saves()).toHaveLength(0);
});

test("a new dashboard whose answer was lost is asked for again, not made twice", async ({ page }) => {
  const overrides = editPage({ title: "Weekly sales", panels: [], variables: [] });
  await open(page, overrides, "/w/acme/dashboards");
  const tries: { name: string; key: string | undefined }[] = [];
  await page.route(`**${WS}/dashboards`, (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    const { name, document } = route.request().postDataJSON() as { name: string; document: object };
    tries.push({ name, key: route.request().headers()["idempotency-key"] });
    return tries.length === 1 ? route.abort() : route.fulfill({ status: 201, json: { ...held(1, document), name } });
  });
  await page.getByRole("main").getByRole("button", { name: "New", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "New dashboard" });
  await dialog.getByLabel("Name").fill("Weekly sales");
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(dialog.getByRole("alert")).toBeVisible();
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(page).toHaveURL(`${SALES_PAGE}?change=1`);
  expect(tries).toHaveLength(2);
  expect(tries[0]?.key).toBeTruthy();
  expect(tries[1]).toEqual(tries[0]);
});

test("a name that is taken many times over is left for one that ends in chance", async ({ page }) => {
  const overrides = editPage({ title: "売上", panels: [], variables: [] });
  await open(page, overrides, "/w/acme/dashboards");
  const tries: { name: string; key: string | undefined }[] = [];
  let lost = false;
  await page.route(`**${WS}/dashboards`, (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    const { name, document } = route.request().postDataJSON() as { name: string; document: object };
    tries.push({ name, key: route.request().headers()["idempotency-key"] });
    if (/^[a-z]+(_\d)?$/.test(name))
      return route.fulfill({
        status: 409,
        json: { error: { code: "CONFLICT", class: "KRISHIV_OBJECT_NAME_TAKEN", message: "in use" } },
      });
    if (lost) return route.fulfill({ status: 201, json: { ...held(1, document), name } });
    lost = true;
    return route.abort();
  });
  await page.getByRole("main").getByRole("button", { name: "New", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "New dashboard" });
  await dialog.getByLabel("Name").fill("売上");
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(dialog.getByRole("alert")).toBeVisible();
  expect(tries).toHaveLength(6);
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(page).toHaveURL(`${SALES_PAGE}?change=1`);
  expect(tries.at(-1)).toEqual(tries[5]);
  expect(tries[5]?.name).toMatch(/_[0-9a-f]{8}$/);
});

test("a new dashboard whose first request still runs is asked for again under the same name", async ({ page }) => {
  await open(page, editPage({ title: "Weekly sales", panels: [], variables: [] }), "/w/acme/dashboards");
  const running = { error: { code: "CONFLICT", class: "KRISHIV_IDEMPOTENCY_IN_PROGRESS", message: "still running" } };
  const tries: { name: string; key: string | undefined }[] = [];
  await page.route(`**${WS}/dashboards`, (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    const { name, document } = route.request().postDataJSON() as { name: string; document: object };
    tries.push({ name, key: route.request().headers()["idempotency-key"] });
    return route.fulfill(
      tries.length === 1 ? { status: 409, json: running } : { status: 201, json: { ...held(1, document), name } },
    );
  });
  await page.getByRole("main").getByRole("button", { name: "New", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "New dashboard" });
  await dialog.getByLabel("Name").fill("Weekly sales");
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(dialog.getByRole("alert")).toBeVisible();
  expect(tries).toHaveLength(1);
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(page).toHaveURL(`${SALES_PAGE}?change=1`);
  expect(tries).toHaveLength(2);
  expect(tries[1]).toEqual(tries[0]);
});

test("a run of somebody else's newer version brings that version into the editor", async ({ page }) => {
  const overrides = editPage();
  const theirs = DOCUMENT.panels.map((p) => (p.id === "orders" ? { ...p, title: "Paid orders" } : p));
  const run = `POST ${ONE}:run`;
  overrides[run] = [
    { status: 412, json: { error: { code: "stale_version", message: "it changed" } } },
    { json: { ...(overrides[run] as { json: object }).json, version: 5 } },
  ];
  overrides[`GET ${ONE}`] = [{ json: held(3, DOCUMENT) }, { json: held(5, { ...DOCUMENT, panels: theirs }) }];
  const { stubs } = await open(page, overrides);
  await expect(handle(page, "Paid orders")).toBeVisible();
  await expect(page.getByRole("region", { name: "Late orders", exact: true }).getByText("Lindqvist AB")).toBeVisible();
  await expect(save(page)).toBeDisabled();
  // Each run names the version it is for: the server refused the first, and nothing of theirs ran unseen.
  const runs = stubs.sent.filter((s) => s.path === `${ONE}:run`).map((s) => s.request.postDataJSON() as object);
  expect(runs).toMatchObject([{ version: 3 }, { version: 5 }]);
});

test("Run on a saved panel runs that panel alone, at the version that is open", async ({ page }) => {
  const overrides = editPage();
  const { stubs } = await open(page, overrides);
  const late = page.getByRole("region", { name: "Late orders", exact: true });
  await expect(late.getByText("Lindqvist AB")).toBeVisible();
  const runs = () =>
    stubs.sent.filter((s) => s.path === `${ONE}:run`).map((s) => s.request.postDataJSON() as Record<string, unknown>);
  expect(runs()).toHaveLength(1);
  // The first answer was the open's own.
  overrides[`POST ${ONE}:run`] = [
    overrides[`POST ${ONE}:run`] as { json: object },
    { json: { version: 3, panels: [{ panel: "late", error_class: "KRISHIV_BUSY", error_message: "try again" }] } },
    { status: 412, json: { error: { code: "stale_version", message: "it changed" } } },
  ];
  await handle(page, "Late orders").click();
  await panel(page).getByRole("button", { name: "Run", exact: true }).click();
  await expect(late).toContainText("KRISHIV_BUSY");
  // The others keep the rows they had.
  await expect(page.getByRole("region", { name: "Orders", exact: true })).toContainText("1,284");
  expect(runs()).toHaveLength(2);
  expect(runs()[1]).toMatchObject({ panels: ["late"], version: 3 });
  // Somebody saved meanwhile, and something is changed here too: nothing of theirs is run or taken.
  await panel(page).getByLabel("Title").fill("Late ones");
  await panel(page).getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.getByRole("region", { name: "Late ones", exact: true })).toContainText(
    "Somebody else saved this dashboard meanwhile.",
  );
  expect(runs()).toHaveLength(3);
});

test("Run after another default period runs the panel with that period", async ({ page }) => {
  const sql = "SELECT * FROM late WHERE at >= :time_from AND at < :time_to";
  const parameters = ["time_from", "time_to"].map((name) => ({ name, type: "timestamp" }));
  const [first] = DOCUMENT.panels;
  const source = { type: "saved_query", name: "late_orders_by_customer" };
  const waits = { ...first, id: "late", title: "Who waits", source, viz: { type: "table" } };
  const { stubs } = await open(page, {
    ...editPage({ panels: [waits], variables: [] }),
    [`GET ${WS}/saved-queries/${LATE}`]: {
      json: { ...held(1, { version: 1, title: "Late", sql, parameters }), id: LATE },
    },
  });
  const statements = () => stubs.sent.filter((s) => s.path === `${WS}/statements` && s.request.method() === "POST");
  await expect(page.getByRole("region", { name: "Who waits", exact: true }).getByText("Lindqvist AB")).toBeVisible();
  await settings(page).getByRole("combobox", { name: "Period" }).selectOption("last_24h");
  await handle(page, "Who waits").click();
  await panel(page).getByRole("button", { name: "Run", exact: true }).click();
  await expect.poll(() => statements().length).toBe(1);
  const sent = statements()[0]?.request.postDataJSON() as { parameters: Record<string, { value: string }> };
  const at = (name: string) => Date.parse(sent.parameters[name]?.value ?? "");
  expect(at("time_to") - at("time_from")).toBe(86_400_000);
});

test("Run after another period does not show the rows of a query that was deleted and made again", async ({ page }) => {
  const sql = "SELECT * FROM late WHERE at >= :time_from";
  const parameters = [{ name: "time_from", type: "timestamp" }];
  const source = { type: "saved_query", name: "late_orders_by_customer" };
  const waits = { ...DOCUMENT.panels[0], id: "late", title: "Who waits", source, viz: { type: "table" } };
  const overrides = editPage({ panels: [waits], variables: [] });
  await open(page, overrides);
  const shown = page.getByRole("region", { name: "Who waits", exact: true });
  await expect(shown.getByText("Lindqvist AB")).toBeVisible();
  const queries = (overrides[`GET ${WS}/saved-queries`] as { json: { items: { id: string }[] } }).json.items;
  const again = "sqry_01jf0aga1n0000000000000000";
  overrides[`GET ${WS}/saved-queries`] = {
    json: { items: queries.map((q) => (q.id === LATE ? { ...q, id: again } : q)) },
  };
  overrides[`GET ${WS}/saved-queries/${again}`] = {
    json: { ...held(1, { version: 1, title: "Late", sql, parameters }), id: again },
  };
  const next = { id: "st-slow", compute: "bi", submitted_at: NOW };
  overrides[`POST ${WS}/statements`] = { json: { ...next, state: "queued" } };
  overrides[`GET ${WS}/statements/st-slow`] = { json: { ...next, state: "running" } };
  await settings(page).getByRole("combobox", { name: "Period" }).selectOption("last_24h");
  await handle(page, "Who waits").click();
  const asked = page.waitForRequest((r) => r.url().endsWith("/statements/st-slow"));
  await panel(page).getByRole("button", { name: "Run", exact: true }).click();
  await asked;
  await expect(shown.getByText(/^Loading /)).toBeAttached();
  await expect(shown.getByText("Lindqvist AB")).toHaveCount(0);
});

test("a filter of listed values is added and taken away", async ({ page }) => {
  const { saves } = await open(page);
  await settings(page).getByRole("button", { name: "Add a filter" }).click();
  const third = settings(page).locator("fieldset.de-filter").nth(2);
  await third.getByLabel("Label", { exact: true }).fill("Carrier");
  await third.getByLabel("Name", { exact: true }).fill("carrier");
  await third.getByRole("combobox", { name: "Values", exact: true }).selectOption({ label: "A list" });
  await third.getByRole("textbox", { name: "Values in the list" }).fill("north\nsouth");
  await settings(page).getByRole("group", { name: "Shop" }).getByRole("button", { name: "Remove filter" }).click();
  await save(page).click();
  await expect.poll(() => saves().length).toBe(1);
  expect(saves()[0]?.document.variables).toMatchObject([
    { name: "region" },
    { name: "carrier", label: "Carrier", kind: { type: "list", values: ["north", "south"] } },
  ]);
});

test("somebody else saved first: both changes are kept, and the next save is against theirs", async ({ page }) => {
  const overrides = editPage();
  const { saves } = await open(page, overrides);
  await settings(page).getByLabel("Title", { exact: true }).fill("Sales, north");
  const theirs = DOCUMENT.panels.map((p) => (p.id === "orders" ? { ...p, title: "Paid orders" } : p));
  overrides[`PATCH ${ONE}`] = { status: 412, json: { error: { code: "PRECONDITION_FAILED", message: "stale" } } };
  overrides[`GET ${ONE}`] = { json: held(5, { ...DOCUMENT, panels: theirs }) };
  await save(page).click();
  const note = page.getByRole("alert").filter({ hasText: "Somebody else saved this dashboard" });
  await expect(note).toContainText("Their changes are in, beside yours");
  await expect(handle(page, "Paid orders")).toBeVisible();
  await expect(settings(page).getByLabel("Title", { exact: true })).toHaveValue("Sales, north");
  await save(page).click();
  await expect.poll(() => saves().length).toBe(2);
  expect(saves()[1]?.match).toMatch(/^"?5"?$/);
  expect(saves()[1]?.document.title).toBe("Sales, north");
});

test("an absent or hidden compute is a hint in each panel, not a failure of the page", async ({ page }) => {
  await open(page, {
    ...editPage(),
    [`POST ${ONE}:run`]: {
      status: 404,
      json: { error: { code: "not_found", class: "KRISHIV_COMPUTE_NOT_FOUND", message: "no", support_id: "s" } },
    },
  });
  await expect(page.getByText("Choose a compute to see rows here.").first()).toBeVisible();
  await expect(page.getByRole("alert")).toHaveCount(0);
});

test("a reader is told that they cannot change it", async ({ page }) => {
  await open(page, {
    ...editPage(),
    [`PATCH ${ONE}`]: { status: 403, json: { error: { code: "PERMISSION_DENIED", message: "no" } } },
  });
  await settings(page).getByLabel("Title", { exact: true }).fill("Mine now");
  await save(page).click();
  await expect(page.getByRole("alert").filter({ hasText: "You cannot change this dashboard" })).toBeVisible();
});

test("leaving with unsaved changes asks first", async ({ page }) => {
  await open(page);
  await settings(page).getByLabel("Title", { exact: true }).fill("Half done");
  await page.getByRole("link", { name: "Done" }).click();
  const ask = page.getByRole("dialog", { name: "Leave without saving?" });
  // The editor, and what it asks, is not shown on a phone.
  await fitsEverywhere(page, ask, { modal: true, from: 768 });
  await ask.getByRole("button", { name: "Keep editing" }).click();
  await expect(page).toHaveURL(`${SALES_PAGE}/edit`);
  await page.getByRole("link", { name: "Done" }).click();
  await ask.getByRole("button", { name: "Leave without saving" }).click();
  await expect(page).toHaveURL(SALES_PAGE);
});

test("after staying with unsaved changes, resting the pointer on a link whose page is missing keeps them", async ({
  page,
}) => {
  const chunks = await refuseNewChunks(page);
  await open(page);
  const title = settings(page).getByLabel("Title", { exact: true });
  await title.fill("Half done");
  await page.getByRole("link", { name: "Done" }).click();
  await page
    .getByRole("dialog", { name: "Leave without saving?" })
    .getByRole("button", { name: "Keep editing" })
    .click();
  const documents: string[] = [];
  page.on("request", (r) => {
    if (r.resourceType() === "document") documents.push(new URL(r.url()).pathname);
  });
  chunks.failing = true;
  await page.getByRole("navigation", { name: "Workspace" }).getByRole("link", { name: "Activity" }).hover();
  await expect.poll(() => chunks.refused).toBeGreaterThan(0);
  // A load from the server would start at once: long enough to see one.
  await page.waitForTimeout(500);
  expect(documents).toEqual([]);
  await expect(page).toHaveURL(`${SALES_PAGE}/edit`);
  await expect(title).toHaveValue("Half done");
});

test("the form of a new dashboard does not load: the list stays, and a reload brings the form", async ({ page }) => {
  const chunks = await refuseNewChunks(page);
  await open(page, editPage(), "/w/acme/dashboards");
  const rows = page.getByRole("list", { name: "Dashboards" }).getByRole("listitem");
  await expect(rows).not.toHaveCount(0);
  chunks.failing = true;
  await page.getByRole("main").getByRole("button", { name: "New", exact: true }).click();
  await expect(page.getByRole("heading", NOT_LOADED)).toBeInViewport();
  expect(chunks.refused).toBeGreaterThan(0);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Dashboards");
  await expect(rows).not.toHaveCount(0);
  chunks.failing = false;
  await page.getByRole("button", { name: "Reload", exact: true }).click();
  await expect(page.getByRole("heading", NOT_LOADED)).toHaveCount(0);
  await page.getByRole("main").getByRole("button", { name: "New", exact: true }).click();
  await expect(page.getByRole("dialog").getByLabel("Name")).toBeVisible();
});

test("a phone is sent to the view", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page);
  await expect(page.getByText("Editing needs a wider screen")).toBeVisible();
  await page.getByRole("link", { name: "Open the dashboard" }).click();
  await expect(page).toHaveURL(SALES_PAGE);
});

/** The workspace has this one compute. */
const only = (name: string): Overrides => ({
  [`GET ${WS}/computes`]: { json: { items: COMPUTES.items.filter((c) => c.name === name) } },
});

test("with one compute the settings show it without a list, and another saved one can be moved to it", async ({
  page,
}) => {
  const { saves } = await open(page, { ...editPage({ compute: "gone" }), ...only("bi") });
  const compute = settings(page).getByRole("group", { name: "Compute" });
  await expect(compute.getByText("gone", { exact: true })).toBeVisible();
  await expect(settings(page).getByRole("combobox", { name: "Compute" })).toHaveCount(0);
  await compute.getByRole("button", { name: "Run on bi" }).click();
  await expect(compute).toHaveText("Compute bi");
  await save(page).click();
  await expect.poll(() => saves().length).toBe(1);
  expect(saves()[0]?.document).toMatchObject({ compute: "bi" });
});

test("the button that moves a dashboard to a compute with the longest name fits", async ({ page }) => {
  const name = "w".repeat(63);
  const items = COMPUTES.items.filter((c) => c.name === "bi").map((c) => ({ ...c, name }));
  await open(page, { ...editPage({ compute: "gone" }), [`GET ${WS}/computes`]: { json: { items } } });
  const button = settings(page).getByRole("button", { name: `Run on ${name}` });
  await expect(button).toBeVisible();
  const [at, side] = [await button.boundingBox(), await settings(page).boundingBox()];
  expect(at!.x + at!.width).toBeLessThanOrEqual(side!.x + side!.width);
  expect(await button.evaluate((e) => e.scrollWidth - e.clientWidth)).toBe(0);
});

test("a new dashboard names the only compute, unless the server takes it by itself", async ({ page }) => {
  for (const [name, stored] of [
    ["bi", "bi"],
    ["default", undefined],
  ] as const) {
    const { stubs } = await open(page, { ...editPage(), ...only(name) }, "/w/acme/dashboards");
    await page.getByRole("main").getByRole("button", { name: "New", exact: true }).click();
    await page.getByRole("dialog").getByLabel("Name").fill("Weekly sales");
    await page.getByRole("dialog").getByRole("button", { name: "Create" }).click();
    const sent = () => stubs.sent.find((s) => s.path === `${WS}/dashboards` && s.request.method() === "POST");
    await expect.poll(sent).toBeDefined();
    const { document } = sent()?.request.postDataJSON() as { document: { compute?: string } };
    expect(document.compute).toBe(stored);
  }
});

test("a registered server is not offered to a dashboard, nor taken for a new one", async ({ page }) => {
  const items = COMPUTES.items.filter((c) => c.name === "bi").map((c) => ({ ...c, backend: "registered" }));
  // Saved with another compute: the list always keeps the saved one.
  const { stubs } = await open(page, {
    ...editPage({ compute: "gone" }),
    [`GET ${WS}/computes`]: { json: { items } },
  });
  const list = settings(page).getByRole("combobox", { name: "Compute" });
  await expect(list.getByRole("option", { name: "gone", exact: true })).toHaveCount(1);
  await expect(list.getByRole("option", { name: "bi", exact: true })).toHaveCount(0);
  await followLink(page, "/w/acme/dashboards");
  await page.getByRole("main").getByRole("button", { name: "New", exact: true }).click();
  await page.getByRole("dialog").getByLabel("Name").fill("Weekly sales");
  await page.getByRole("dialog").getByRole("button", { name: "Create" }).click();
  const sent = () => stubs.sent.find((s) => s.path === `${WS}/dashboards` && s.request.method() === "POST");
  await expect.poll(sent).toBeDefined();
  expect((sent()?.request.postDataJSON() as { document: object }).document).not.toHaveProperty("compute");
});

test("a dashboard saved with the name default runs on it already: nothing to move", async ({ page }) => {
  await open(page, { ...editPage({ compute: "default" }), ...only("default") });
  const compute = settings(page).getByRole("group", { name: "Compute" });
  await expect(compute).toHaveText("Compute default");
  await expect(compute.getByRole("button")).toHaveCount(0);
});

test("a new dashboard names the compute there is now, not one that was read before and is gone", async ({ page }) => {
  const overrides: Overrides = { ...editPage(), ...only("bi") };
  const { stubs } = await open(page, overrides);
  await expect(settings(page).getByRole("group", { name: "Compute" })).toBeVisible();
  // At once: the list read before is not out of date by its age.
  Object.assign(overrides, only("etl-m"));
  await followLink(page, "/w/acme/dashboards");
  await page.getByRole("main").getByRole("button", { name: "New", exact: true }).click();
  await page.getByRole("dialog").getByLabel("Name").fill("Weekly sales");
  await page.getByRole("dialog").getByRole("button", { name: "Create" }).click();
  const sent = () => stubs.sent.find((s) => s.path === `${WS}/dashboards` && s.request.method() === "POST");
  await expect.poll(sent).toBeDefined();
  expect(sent()?.request.postDataJSON()).toMatchObject({ document: { compute: "etl-m" } });
});

const MADE = { status: 201, json: held(1, { ...DOCUMENT, title: "Weekly sales", panels: [], variables: [] }) };
/** Holds the reads of the computes from now on; the answer to the first is let go with `free`. */
async function holdComputes(page: Page) {
  const free: (() => void)[] = [];
  await page.route(
    (url) => url.pathname === `${WS}/computes`,
    async (route) => {
      await new Promise<void>((done) => free.push(done));
      await route.fallback();
    },
  );
  return free;
}

test("a new dashboard stays in its workspace when another one is opened while it is made", async ({ page }) => {
  const made = { ...editPage(), ...only("bi"), [`POST ${WS}/dashboards`]: MADE };
  const { stubs } = await open(page, made, "/w/acme/dashboards");
  const free = await holdComputes(page);
  await page.getByRole("main").getByRole("button", { name: "New", exact: true }).click();
  await page.getByRole("dialog").getByLabel("Name").fill("Weekly sales");
  await page.getByRole("dialog").getByRole("button", { name: "Create" }).click();
  await expect.poll(() => free.length).toBe(1);
  await followLink(page, "/w/beta");
  const answer = page.waitForResponse((r) => r.request().method() === "POST" && r.url().endsWith("/dashboards"));
  free[0]!();
  expect((await answer).status()).toBe(201);
  // Time for a move to the editor, which must not come.
  await page.waitForTimeout(500);
  await stubs.settled();
  await expect(page).toHaveURL(/\/w\/beta$/);
  const posts = stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith("/dashboards"));
  expect(posts.map((s) => s.path)).toEqual([`${WS}/dashboards`]);
});

test("the same name sent again from the window opened anew makes one dashboard", async ({ page }) => {
  const overrides: Overrides = { ...editPage(), ...only("bi"), [`POST ${WS}/dashboards`]: MADE };
  const { stubs } = await open(page, overrides, "/w/acme/dashboards");
  const free = await holdComputes(page);
  const dialog = page.getByRole("dialog", { name: "New dashboard" });
  const send = async () => {
    await page.getByRole("main").getByRole("button", { name: "New", exact: true }).click();
    await dialog.getByLabel("Name").fill("Weekly sales");
    await dialog.getByRole("button", { name: "Create" }).click();
  };
  await send();
  await expect.poll(() => free.length).toBe(1);
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  await send();
  // Time for a second creation to read the computes too, which must not come.
  await page.waitForTimeout(500);
  for (const go of free) go();
  await expect(page).toHaveURL(`${SALES_PAGE}?change=1`);
  expect(stubs.sent.filter((s) => s.method === "POST" && s.path === `${WS}/dashboards`)).toHaveLength(1);
});

/** Holds the answers of one kind of request until the returned call; counts what was asked. */
async function hold(page: Page, method: string, path: string) {
  let answer = (): void => undefined;
  const held = new Promise<void>((done) => (answer = done));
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
  return { count, answer: () => answer() };
}

/** Sends "Weekly sales" from the "New dashboard" window. */
const sendNew = async (page: Page) => {
  await page.getByRole("main").getByRole("button", { name: "New", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "New dashboard" });
  await dialog.getByLabel("Name").fill("Weekly sales");
  await dialog.getByRole("button", { name: "Create" }).click();
  return dialog;
};
/** The page looks again at what it shows, a minute later. */
const lookAgain = async (page: Page) => {
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
};

test("the next person's new dashboard is not the one the last person was still making", async ({ page }) => {
  const overrides: Overrides = { ...editPage(), ...only("bi"), [`POST ${WS}/dashboards`]: MADE };
  const { stubs } = await open(page, overrides, "/w/acme/dashboards");
  const first = await hold(page, "POST", `${WS}/dashboards`);
  const keys: (string | undefined)[] = [];
  page.on("request", (r) => {
    if (r.method() === "POST" && r.url().endsWith("/dashboards")) keys.push(r.headers()["idempotency-key"]);
  });
  const dialog = await sendNew(page);
  await expect.poll(() => first.count.asked).toBe(1);
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  overrides["GET /api/v1/me"] = { json: { ...ME, id: "usr_ben", name: "Ben Ito" } };
  const asked = () => stubs.sent.filter((s) => s.path === "/api/v1/me").length;
  const before = asked();
  await lookAgain(page);
  await expect.poll(asked).toBeGreaterThan(before);
  await stubs.idle();
  await sendNew(page);
  await expect.poll(() => first.count.asked).toBe(2);
  expect(new Set(keys).size).toBe(2);
  first.answer();
  await expect(page).toHaveURL(`${SALES_PAGE}?change=1`);
});

test("a dashboard is not opened for the next person who signs in right after it was made", async ({ page }) => {
  const overrides: Overrides = { ...editPage(), ...only("bi"), [`POST ${WS}/dashboards`]: MADE };
  const { stubs } = await open(page, overrides, "/w/acme/dashboards");
  const post = await hold(page, "POST", `${WS}/dashboards`);
  await sendNew(page);
  await expect.poll(() => post.count.asked).toBe(1);
  const names = await hold(page, "GET", "/api/v1/org/workspaces");
  post.answer();
  await expect.poll(() => names.count.asked).toBe(1);
  overrides["GET /api/v1/me"] = { json: { ...ME, id: "usr_ben", name: "Ben Ito" } };
  const asked = () => stubs.sent.filter((s) => s.path === "/api/v1/me").length;
  const before = asked();
  await lookAgain(page);
  await expect.poll(asked).toBeGreaterThan(before);
  await page.waitForTimeout(500);
  names.answer();
  await page.waitForTimeout(1_000);
  expect(new URL(page.url()).pathname).toBe("/w/acme/dashboards");
});

test("the same name sent again while the address of the one just made is read makes one dashboard", async ({
  page,
}) => {
  const overrides: Overrides = { ...editPage(), ...only("bi"), [`POST ${WS}/dashboards`]: MADE };
  const { stubs } = await open(page, overrides, "/w/acme/dashboards");
  const post = await hold(page, "POST", `${WS}/dashboards`);
  const dialog = await sendNew(page);
  await expect.poll(() => post.count.asked).toBe(1);
  const names = await hold(page, "GET", "/api/v1/org/workspaces");
  post.answer();
  await expect.poll(() => names.count.asked).toBe(1);
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  await sendNew(page);
  await page.waitForTimeout(300);
  names.answer();
  await expect(page).toHaveURL(`${SALES_PAGE}?change=1`);
  expect(stubs.sent.filter((s) => s.method === "POST" && s.path === `${WS}/dashboards`)).toHaveLength(1);
});

test("the same name sent again makes one dashboard when the workspaces cannot be read meanwhile", async ({ page }) => {
  const overrides: Overrides = { ...editPage(), ...only("bi"), [`POST ${WS}/dashboards`]: MADE };
  const { stubs } = await open(page, overrides, "/w/acme/dashboards");
  const post = await hold(page, "POST", `${WS}/dashboards`);
  const dialog = await sendNew(page);
  await expect.poll(() => post.count.asked).toBe(1);
  const names = await hold(page, "GET", "/api/v1/org/workspaces");
  post.answer();
  await expect.poll(() => names.count.asked).toBe(1);
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  await sendNew(page);
  const list = overrides["GET /api/v1/org/workspaces"] ?? { json: WORKSPACES };
  overrides["GET /api/v1/org/workspaces"] = {
    status: 503,
    json: { error: { code: "KRISHIV_UNAVAILABLE", message: "away" } },
  };
  names.answer();
  const create = dialog.getByRole("button", { name: "Create", exact: true });
  await expect(create).toBeVisible({ timeout: 15_000 });
  overrides["GET /api/v1/org/workspaces"] = list;
  await create.click();
  await expect(page).toHaveURL(`${SALES_PAGE}?change=1`);
  expect(stubs.sent.filter((s) => s.method === "POST" && s.path === `${WS}/dashboards`)).toHaveLength(1);
});

test("the same name makes one dashboard when the first was made while the window was open again", async ({ page }) => {
  const overrides: Overrides = { ...editPage(), ...only("bi"), [`POST ${WS}/dashboards`]: MADE };
  const { stubs } = await open(page, overrides, "/w/acme/dashboards");
  const posts = () => stubs.sent.filter((s) => s.method === "POST" && s.path === `${WS}/dashboards`).length;
  const post = await hold(page, "POST", `${WS}/dashboards`);
  const dialog = await sendNew(page);
  await expect.poll(() => post.count.asked).toBe(1);
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  await page.getByRole("main").getByRole("button", { name: "New", exact: true }).click();
  post.answer();
  await expect.poll(posts).toBe(1);
  await stubs.idle();
  await dialog.getByLabel("Name").fill("Weekly sales");
  await dialog.getByRole("button", { name: "Create", exact: true }).click();
  await expect(page).toHaveURL(`${SALES_PAGE}?change=1`);
  expect(posts()).toBe(1);
});

test("the same name makes one dashboard and opens it as it is now, changed in another tab", async ({ page }) => {
  const overrides: Overrides = { ...editPage(), ...only("bi"), [`POST ${WS}/dashboards`]: MADE };
  const { stubs } = await open(page, overrides, "/w/acme/dashboards");
  const posts = () => stubs.sent.filter((s) => s.method === "POST" && s.path === `${WS}/dashboards`).length;
  const post = await hold(page, "POST", `${WS}/dashboards`);
  const dialog = await sendNew(page);
  await expect.poll(() => post.count.asked).toBe(1);
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  await page.getByRole("main").getByRole("button", { name: "New", exact: true }).click();
  post.answer();
  await expect.poll(posts).toBe(1);
  await stubs.idle();
  const now = held(2, { ...DOCUMENT, title: "Weekly sales, north", panels: [], variables: [] });
  overrides[`GET ${WS}/dashboards/${SALES}`] = { json: now };
  await dialog.getByLabel("Name").fill("Weekly sales");
  await dialog.getByRole("button", { name: "Create", exact: true }).click();
  await expect(page).toHaveURL(`${SALES_PAGE}?change=1`);
  await expect(page.getByRole("heading", { level: 1, name: "Weekly sales, north" })).toBeVisible();
  expect(posts()).toBe(1);
});

test("a dashboard whose creation had no answer is opened as it is now by the next try", async ({ page }) => {
  const away = { status: 503, json: { error: { code: "KRISHIV_UNAVAILABLE", message: "away" } } };
  const overrides: Overrides = { ...editPage(), ...only("bi"), [`POST ${WS}/dashboards`]: away };
  const { stubs } = await open(page, overrides, "/w/acme/dashboards");
  const dialog = await sendNew(page);
  await expect(dialog.getByRole("alert")).toBeVisible();
  // It was made all the same, and changed in another tab: the same key gets the first answer again.
  overrides[`POST ${WS}/dashboards`] = MADE;
  const now = held(2, { ...DOCUMENT, title: "Weekly sales, north", panels: [], variables: [] });
  overrides[`GET ${WS}/dashboards/${SALES}`] = { json: now };
  await dialog.getByRole("button", { name: "Create", exact: true }).click();
  await expect(page).toHaveURL(`${SALES_PAGE}?change=1`);
  await expect(page.getByRole("heading", { level: 1, name: "Weekly sales, north" })).toBeVisible();
  const posts = stubs.sent.filter((s) => s.method === "POST" && s.path === `${WS}/dashboards`);
  expect(posts.length).toBeGreaterThan(1);
});

test("a dashboard made after its page was left is not opened", async ({ page }) => {
  const overrides: Overrides = { ...editPage(), ...only("bi"), [`POST ${WS}/dashboards`]: MADE };
  const { stubs } = await open(page, overrides, "/w/acme/dashboards");
  const post = await hold(page, "POST", `${WS}/dashboards`);
  const dialog = await sendNew(page);
  await expect.poll(() => post.count.asked).toBe(1);
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  await page.getByRole("navigation").getByRole("link", { name: "Home" }).first().click();
  await expect(page).toHaveURL(/\/w\/acme$/);
  post.answer();
  await page.waitForTimeout(500);
  await stubs.idle();
  await expect(page).toHaveURL(/\/w\/acme$/);
});

test("a dashboard that was made is opened by the next try when who is signed in could not be read", async ({
  page,
}) => {
  const overrides: Overrides = { ...editPage(), ...only("bi"), [`POST ${WS}/dashboards`]: MADE };
  const { stubs } = await open(page, overrides, "/w/acme/dashboards");
  const first = await hold(page, "POST", `${WS}/dashboards`);
  const dialog = await sendNew(page);
  await expect.poll(() => first.count.asked).toBe(1);
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  await sendNew(page);
  await expect(dialog.getByRole("button", { name: "Creating" })).toBeVisible();
  await stubs.idle();
  overrides["GET /api/v1/me"] = { status: 503, json: { error: { code: "KRISHIV_UNAVAILABLE", message: "away" } } };
  first.answer();
  await expect(dialog.getByRole("button", { name: "Create", exact: true })).toBeVisible({ timeout: 15_000 });
  overrides["GET /api/v1/me"] = { json: ME };
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(page).toHaveURL(`${SALES_PAGE}?change=1`);
  expect(stubs.sent.filter((s) => s.method === "POST" && s.path === `${WS}/dashboards`)).toHaveLength(1);
});

test("a new dashboard is not made once another person is signed in", async ({ page }) => {
  const overrides: Overrides = { ...editPage(), ...only("bi"), [`POST ${WS}/dashboards`]: MADE };
  const { stubs } = await open(page, overrides, "/w/acme/dashboards");
  const free = await holdComputes(page);
  await page.getByRole("main").getByRole("button", { name: "New", exact: true }).click();
  await page.getByRole("dialog").getByLabel("Name").fill("Weekly sales");
  await page.getByRole("dialog").getByRole("button", { name: "Create" }).click();
  await expect.poll(() => free.length).toBe(1);
  overrides["GET /api/v1/me"] = { json: { ...ME, id: "usr_ben", name: "Ben Ito" } };
  const asked = () => stubs.sent.filter((s) => s.path === "/api/v1/me").length;
  const before = asked();
  free[0]!();
  await expect.poll(asked).toBeGreaterThan(before);
  await page.waitForTimeout(500);
  expect(stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith("/dashboards"))).toEqual([]);
});

test("a new dashboard stays in its workspace when the name goes to another one while it is made", async ({ page }) => {
  const overrides: Overrides = { ...editPage(), ...only("bi"), [`POST ${WS}/dashboards`]: MADE };
  const { stubs } = await open(page, overrides, "/w/acme/dashboards");
  const free = await holdComputes(page);
  await page.getByRole("main").getByRole("button", { name: "New", exact: true }).click();
  await page.getByRole("dialog").getByLabel("Name").fill("Weekly sales");
  await page.getByRole("dialog").getByRole("button", { name: "Create" }).click();
  await expect.poll(() => free.length).toBe(1);
  // A read answered 404 makes the page look the names up anew: acme is the other workspace now.
  const [acme, beta] = WORKSPACES.items;
  overrides["GET /api/v1/org/workspaces"] = {
    json: {
      items: [
        { ...acme, name: "acme-old" },
        { ...beta, name: "acme" },
      ],
    },
  };
  overrides[`GET ${WS}/dashboards`] = { status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "none" } } };
  const names = () => stubs.sent.filter((s) => s.path === "/api/v1/org/workspaces").length;
  const before = names();
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await expect.poll(names).toBeGreaterThan(before);
  await stubs.settled().catch(() => undefined);
  free[0]!();
  const posts = () => stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith("/dashboards"));
  await expect.poll(() => posts().map((s) => s.path)).toEqual([`${WS}/dashboards`]);
  // The dashboard opens by the workspace's id: the name leads to the other one.
  await expect(page).toHaveURL(new RegExp(`${WS.replace("/api/v1", "")}/dashboards/[^/?]+\\?change=1$`));
});
