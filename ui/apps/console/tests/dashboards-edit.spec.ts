// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// DB2-2: the dashboard editor: make one, add panels, place them with the keys and the pointer, filters, undo, and a save
// that is refused, late or against somebody else's.
import { expect, test, type Page } from "@playwright/test";
import { NOT_LOADED, refuseNewChunks } from "./chunks";
import { ALL_RIGHTS, DOCUMENT, editPage, MEERA, SALES, SALES_PAGE, WS } from "./dashboards-stubs";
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
const panel = (page: Page) => page.getByRole("complementary", { name: "Panel settings" });

test("a new dashboard: the name follows the title, one in use is said, and it opens in the editor", async ({
  page,
}) => {
  const create = `POST ${WS}/dashboards`;
  const overrides: Overrides = {
    ...editPage({ title: "Weekly sales", panels: [], variables: [] }),
    [create]: { status: 409, json: { error: { code: "CONFLICT", message: "in use" } } },
  };
  const { stubs } = await open(page, overrides, "/w/acme/dashboards");
  await page.getByRole("button", { name: "New dashboard" }).click();
  const dialog = page.getByRole("dialog");
  await fitsEverywhere(page, dialog, { modal: true });
  await dialog.getByLabel("Title").fill("Weekly sales");
  await expect(dialog.getByLabel("Name")).toHaveValue("weekly_sales");
  await dialog.getByRole("button", { name: "Create dashboard" }).click();
  await expect(dialog.getByText("A dashboard with this name exists. Choose another name.")).toBeVisible();

  overrides[create] = { status: 201, json: held(1, { ...DOCUMENT, title: "Weekly sales", panels: [], variables: [] }) };
  await dialog.getByLabel("Name").fill("weekly_sales_2");
  await dialog.getByRole("button", { name: "Create dashboard" }).click();
  await expect(page).toHaveURL(`${SALES_PAGE}/edit`);
  await expect(page.getByRole("heading", { level: 1, name: "Edit Weekly sales" })).toBeVisible();
  await expect(page.getByText("Nothing on this dashboard yet")).toBeVisible();
  const sent = stubs.sent.filter((s) => s.path === `${WS}/dashboards` && s.request.method() === "POST").at(-1);
  expect(sent?.request.headers()["idempotency-key"]).toMatch(/^[0-9a-f-]{36}$/);
  expect(sent?.request.postDataJSON()).toMatchObject({
    name: "weekly_sales_2",
    document: { version: 1, title: "Weekly sales", panels: [] },
  });
});

test("the view has a link to the editor, and Done goes back", async ({ page }) => {
  await open(page, editPage(), SALES_PAGE);
  await page.getByRole("link", { name: "Edit", exact: true }).click();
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
  await expect(page.getByRole("link", { name: "Edit", exact: true })).toHaveCount(0);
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
  await settings(page).getByRole("button", { name: "Add a panel" }).click();
  await expect(panel(page).getByLabel("Title")).toBeFocused();
  await panel(page).getByLabel("Title").fill("Who waits");
  await panel(page).getByRole("combobox", { name: "Saved query" }).selectOption("late_orders_by_customer");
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
  await settings(page).getByRole("button", { name: "Add a panel" }).click();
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
  const rows = page.getByRole("region", { name: "List of dashboards" }).locator("tbody tr");
  await expect(rows).not.toHaveCount(0);
  chunks.failing = true;
  await page.getByRole("button", { name: "New dashboard" }).click();
  await expect(page.getByRole("heading", NOT_LOADED)).toBeInViewport();
  expect(chunks.refused).toBeGreaterThan(0);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Dashboards");
  await expect(rows).not.toHaveCount(0);
  chunks.failing = false;
  await page.getByRole("button", { name: "Reload", exact: true }).click();
  await expect(page.getByRole("heading", NOT_LOADED)).toHaveCount(0);
  await page.getByRole("button", { name: "New dashboard" }).click();
  await expect(page.getByRole("dialog").getByLabel("Title")).toBeVisible();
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
    await page.getByRole("button", { name: "New dashboard" }).click();
    await page.getByRole("dialog").getByLabel("Title").fill("Weekly sales");
    await page.getByRole("dialog").getByRole("button", { name: "Create dashboard" }).click();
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
  await page.getByRole("button", { name: "New dashboard" }).click();
  await page.getByRole("dialog").getByLabel("Title").fill("Weekly sales");
  await page.getByRole("dialog").getByRole("button", { name: "Create dashboard" }).click();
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
  await page.getByRole("button", { name: "New dashboard" }).click();
  await page.getByRole("dialog").getByLabel("Title").fill("Weekly sales");
  await page.getByRole("dialog").getByRole("button", { name: "Create dashboard" }).click();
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
  await page.getByRole("button", { name: "New dashboard" }).click();
  await page.getByRole("dialog").getByLabel("Title").fill("Weekly sales");
  await page.getByRole("dialog").getByRole("button", { name: "Create dashboard" }).click();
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

test("a new dashboard is not made once another person is signed in", async ({ page }) => {
  const overrides: Overrides = { ...editPage(), ...only("bi"), [`POST ${WS}/dashboards`]: MADE };
  const { stubs } = await open(page, overrides, "/w/acme/dashboards");
  const free = await holdComputes(page);
  await page.getByRole("button", { name: "New dashboard" }).click();
  await page.getByRole("dialog").getByLabel("Title").fill("Weekly sales");
  await page.getByRole("dialog").getByRole("button", { name: "Create dashboard" }).click();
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
  await page.getByRole("button", { name: "New dashboard" }).click();
  await page.getByRole("dialog").getByLabel("Title").fill("Weekly sales");
  await page.getByRole("dialog").getByRole("button", { name: "Create dashboard" }).click();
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
  // The editor opens by the workspace's id: the name leads to the other one.
  await expect(page).toHaveURL(new RegExp(`${WS.replace("/api/v1", "")}/dashboards/[^/]+/edit$`));
});
