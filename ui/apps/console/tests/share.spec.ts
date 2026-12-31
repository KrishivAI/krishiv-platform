// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Share dialog and the lists of shares: adding several people at once with a level, a change of level that gives
// before it takes, so a call that fails in between never leaves someone without access, removing, one's own access only
// after asking, warnings with the parent to share too, Copy link; Shared with me and Shared by me.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page, type Request } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { ME, NOW, OBJECT_ORDER, stubApi, WORKSPACE, WORKSPACES, WS_MEMBERS, type Overrides } from "./stubs";

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const PAGE = "/w/acme/catalog/main/sales/order";
const TABLE = "table/obj_order";
const SCHEMA = "schema/sch_sales";
const CATALOG = "catalog/cat_main";
type Ref = { kind: string; id: string; name?: string };
type Row = { grantee: Ref; verb: string; kind: string; source: unknown; expires_at?: string };
type Change = { object: string; grantee: string; verbs: string[]; kind?: string; expires_at?: string | null };

const ref = (name: string): Ref => {
  const found = WS_MEMBERS.items.find((x) => x.name === name)?.principal;
  if (!found) throw new Error(`no stub member ${name}`);
  return found as Ref;
};
const ASHA = ref("Asha Rao");
const ENG = ref("data-eng");
const ANALYTICS = ref("analytics");
const OWNER: Ref = { kind: "person", id: "usr_owner", name: "Omar Haddad" };
const row = (grantee: Ref, verb: string, source: unknown = "direct", expires_at?: string): Row => ({
  grantee,
  verb,
  kind: "",
  source,
  ...(expires_at && { expires_at }),
});

/** A server that keeps the grants: a write changes what the next read answers. `refuse` answers a write with a 500. */
async function open(
  page: Page,
  grants: Record<string, Row[]>,
  {
    query = "?share=1",
    refuse = () => false,
    manages = () => true,
    warnings = () => [],
    ticking = false,
    overrides = {},
  }: {
    query?: string;
    refuse?: (method: string, change: Change) => boolean;
    manages?: (object: string) => boolean;
    warnings?: () => { code: string; grantee: Ref }[];
    /** The page's clock can be moved on, with its timers. */
    ticking?: boolean;
    overrides?: Overrides;
  } = {},
) {
  const writes: (Change & { method: string })[] = [];
  await (ticking ? page.clock.install({ time: new Date(NOW) }) : page.clock.setFixedTime(new Date(NOW)));
  const stubs = await stubApi(page, {
    "GET /api/v1/me": { json: { ...ME, id: ASHA.id } },
    [`GET ${W}/objects/obj_order`]: { json: { ...OBJECT_ORDER, id: "obj_order" } },
    ...overrides,
  });
  const names = new Map([ASHA, ENG, ANALYTICS].map((r) => [r.id, r]));
  const answer = (object: string) => ({ owner: OWNER, items: grants[object] ?? [], warnings: warnings() });
  await page.route(
    (url) => url.pathname === `${W}/grants`,
    async (route, request: Request) => {
      const method = request.method();
      if (method === "GET") {
        const at = new URL(request.url()).searchParams;
        const all = answer(at.get("object") ?? "");
        const who = at.get("grantee");
        await route.fulfill({ json: who ? { ...all, items: all.items.filter((g) => g.grantee.id === who) } : all });
        return;
      }
      const change = request.postDataJSON() as Change;
      writes.push({ method, ...change });
      if (refuse(method, change)) {
        await route.fulfill({ status: 500, json: ERROR });
        return;
      }
      const held = (grants[change.object] ?? []).filter(
        (g) => g.source !== "direct" || g.grantee.id !== change.grantee || !change.verbs.includes(g.verb),
      );
      const who = names.get(change.grantee) ?? { kind: "person", id: change.grantee, name: change.grantee };
      const given = change.verbs.map((v) => row(who, v, "direct", change.expires_at ?? undefined));
      grants[change.object] = method === "POST" ? [...held, ...given] : held;
      await (method === "POST" ? route.fulfill({ json: answer(change.object) }) : route.fulfill({ status: 204 }));
    },
  );
  await page.route(
    (url) => url.pathname === `${W}/access:explain`,
    async (route, request) => {
      const { object, verb } = request.postDataJSON() as { object: string; verb: string };
      await route.fulfill({ json: { allowed: verb === "READ" || manages(object), chain: [] } });
    },
  );
  await page.route(
    (url) => url.pathname === `${W}/lookup`,
    async (route, request) => {
      const name = new URL(request.url()).searchParams.get("name") ?? "";
      const depth = name.split(".").length;
      const item =
        depth === 1
          ? { id: "cat_main", kind: "catalog", full_name: "main" }
          : depth === 2
            ? { id: "sch_sales", kind: "schema", full_name: "main.sales" }
            : { id: "obj_order", kind: "table", full_name: "main.sales.order" };
      await route.fulfill({ json: { items: [item] } });
    },
  );
  await page.goto(PAGE + query);
  await stubs.settled();
  return { stubs, writes, grants };
}
const dialog = (page: Page) => page.getByRole("dialog", { name: "Share main.sales.order" });
const level = (page: Page, name: string) => page.getByRole("combobox", { name: `Access of ${name}` });
const view = (who: Ref, expires_at?: string) => [row(who, "READ", "direct", expires_at)];

test("Share is there for whoever manages the object and opens the dialog; Copy link is always there", async ({
  page,
}) => {
  await open(page, {}, { query: "" });
  await page.getByRole("button", { name: "More actions: main.sales.order" }).click();
  await expect(page.getByRole("menuitem", { name: "Copy link" })).toBeVisible();
  await page.getByRole("menuitem", { name: "Share", exact: true }).click();
  await expect(dialog(page)).toBeVisible();
  await expect(page).toHaveURL(/\?share=1$/);
  await expect(dialog(page).getByText("Omar Haddad")).toBeVisible();
  await expect(dialog(page).getByText("It is not shared with anyone here yet.")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(dialog(page)).toBeHidden();
  await expect(page).toHaveURL(new RegExp(`${PAGE}$`));
  await expect(page.getByRole("button", { name: "More actions: main.sales.order" })).toBeFocused();
});

test("without MANAGE there is no Share, also with ?share=1 in the address", async ({ page }) => {
  await open(page, {}, { manages: () => false });
  await page.getByRole("button", { name: "More actions: main.sales.order" }).click();
  await expect(page.getByRole("menuitem", { name: "Copy link" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "Share", exact: true })).toHaveCount(0);
  await expect(dialog(page)).toHaveCount(0);
});

test("several people are added at once; the one that fails stays picked and is named", async ({ page }) => {
  const { writes } = await open(
    page,
    { [TABLE]: view(ENG) },
    { refuse: (_, change) => change.grantee === ANALYTICS.id },
  );
  const search = dialog(page).getByRole("searchbox", { name: "Person, team, service principal or agent" });
  await dialog(page).getByRole("button", { name: "Share", exact: true }).click();
  await expect(dialog(page).getByText("Choose who to share with.")).toBeVisible();
  await search.fill("data");
  await expect(dialog(page).getByRole("checkbox", { name: /data-eng already has access/ })).toBeDisabled();
  await search.fill("a");
  await dialog(page)
    .getByRole("checkbox", { name: /^Asha Rao/ })
    .check();
  await search.fill("ana");
  await dialog(page)
    .getByRole("checkbox", { name: /^analytics/ })
    .check();
  await expect(dialog(page).getByRole("checkbox", { name: /^Asha Rao/ })).toBeChecked();
  const access = dialog(page).getByRole("combobox", { name: "Access", exact: true });
  // Who gets what is said before it is shared.
  await expect(access).toHaveAccessibleDescription(
    "What Asha Rao and analytics will get: Open and read, including the last results.",
  );
  await expect(access).toHaveValue("view");
  await access.selectOption("edit");
  await dialog(page).getByRole("button", { name: "Share", exact: true }).click();
  await expect(dialog(page).getByText("Not shared with analytics:")).toBeVisible();
  await expect(dialog(page).getByRole("checkbox", { name: /^analytics/ })).toBeChecked();
  await expect(level(page, "Asha Rao")).toHaveValue("edit");
  expect(writes.map((w) => [w.method, w.grantee, w.verbs, w.expires_at])).toEqual([
    ["POST", ASHA.id, ["READ", "WRITE"], null],
    ["POST", ANALYTICS.id, ["READ", "WRITE"], null],
  ]);
});

test("an agent is offered Can view at most on a table", async ({ page }) => {
  await open(page, {});
  await dialog(page).getByRole("searchbox").fill("fore");
  await dialog(page)
    .getByRole("checkbox", { name: /^forecaster/ })
    .check();
  const access = dialog(page).getByRole("combobox", { name: "Access", exact: true });
  await expect(access.getByRole("option", { name: "Can edit" })).toBeDisabled();
  await expect(access.getByRole("option", { name: "Can manage" })).toBeDisabled();
  await expect(access).toHaveValue("view");
});

test("a level goes up and down again, and keeps the end it has", async ({ page }) => {
  const until = "2026-12-31T17:00:30Z";
  const { writes, grants } = await open(page, { [TABLE]: view(ENG, until) });
  await level(page, "data-eng").selectOption("edit");
  await expect(dialog(page).getByText("data-eng: Can edit.")).toBeAttached();
  await expect(level(page, "data-eng")).toHaveValue("edit");
  await level(page, "data-eng").selectOption("view");
  await expect(dialog(page).getByText("data-eng: Can view.")).toBeAttached();
  await expect(level(page, "data-eng")).toHaveValue("view");
  expect(writes).toEqual([
    { method: "POST", object: TABLE, grantee: ENG.id, verbs: ["WRITE"], expires_at: until },
    { method: "DELETE", object: TABLE, grantee: ENG.id, verbs: ["WRITE"] },
  ]);
  expect(grants[TABLE]?.map((g) => g.verb)).toEqual(["READ"]);
});

test("a level change whose second call fails leaves the old access or more, and says so", async ({ page }) => {
  const { writes, grants } = await open(
    page,
    { [TABLE]: [row(ENG, "MANAGE")] },
    { refuse: (method) => method === "DELETE" },
  );
  await level(page, "data-eng").selectOption("view");
  await expect(dialog(page).getByText("The access of data-eng was not changed:")).toBeVisible();
  await expect(level(page, "data-eng")).toHaveValue("manage");
  await expect(level(page, "data-eng")).toBeEnabled();
  expect(writes.map((w) => [w.method, w.verbs])).toEqual([
    ["POST", ["READ"]],
    ["DELETE", ["MANAGE"]],
  ]);
  expect(grants[TABLE]?.map((g) => g.verb).sort()).toEqual(["MANAGE", "READ"]);
});

test("a share that ends while the dialog is open leaves the list", async ({ page }) => {
  const soon = new Date(Date.parse(NOW) + 5 * 60_000).toISOString();
  await open(page, { [TABLE]: [...view(ENG, soon), ...view(ANALYTICS)] }, { ticking: true });
  await expect(level(page, "data-eng")).toBeVisible();
  await page.clock.fastForward("06:00");
  await expect(level(page, "data-eng")).toBeHidden();
  await expect(level(page, "analytics")).toBeVisible();
});

test("Remove takes all direct access away; what comes from a parent stays, with a link to it", async ({ page }) => {
  const { grants } = await open(page, {
    [TABLE]: [row(ENG, "READ"), row(ENG, "WRITE"), row(ENG, "READ", { inherited_from: SCHEMA })],
  });
  await dialog(page).getByRole("button", { name: "Remove the access of data-eng" }).click();
  await expect(level(page, "data-eng")).toHaveCount(0);
  await expect(dialog(page).getByText("data-eng has no direct access any more.")).toBeAttached();
  await expect(dialog(page).getByRole("link", { name: "from main.sales" })).toHaveAttribute(
    "href",
    "/w/acme/catalog/main/sales?kind=schema",
  );
  expect(grants[TABLE]?.map((g) => g.source)).toEqual([{ inherited_from: SCHEMA }]);
});

test("one's own Can manage goes only after asking", async ({ page }) => {
  const grants: Record<string, Row[]> = { [TABLE]: [row(ASHA, "MANAGE"), row(ENG, "READ")] };
  const { writes } = await open(page, grants, {
    manages: (object) => (grants[object] ?? []).some((g) => g.grantee.id === ASHA.id && g.verb === "MANAGE"),
  });
  await expect(dialog(page).getByText("Asha Rao (you)")).toBeVisible();
  await level(page, "Asha Rao").selectOption("view");
  const ask = page.getByRole("dialog", { name: "Change your own access?" });
  await ask.getByRole("button", { name: "Cancel" }).click();
  await expect(ask).toBeHidden();
  await expect(level(page, "Asha Rao")).toHaveValue("manage");
  expect(writes).toEqual([]);
  await level(page, "Asha Rao").selectOption("view");
  await ask.getByRole("button", { name: "Change my access" }).click();
  // Sharing went with it: the dialog and its button leave, and the address and the focus are as after a close.
  await expect(dialog(page)).toBeHidden();
  await expect(page).toHaveURL(new RegExp(`${PAGE}$`));
  await expect(page.getByRole("button", { name: "More actions: main.sales.order" })).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("menuitem", { name: "Copy link" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "Share", exact: true })).toHaveCount(0);
  expect(writes.map((w) => w.method)).toEqual(["POST", "DELETE"]);
});

test("a share that opens nothing names the parent and shares it too", async ({ page }) => {
  const grants: Record<string, Row[]> = { [TABLE]: view(ENG), [CATALOG]: [row(ENG, "USE")] };
  const { writes } = await open(page, grants, {
    warnings: () => (grants[SCHEMA] ? [] : [{ code: "parent_not_visible", grantee: ENG }]),
  });
  await expect(dialog(page).getByText("data-eng cannot open main.sales, so this share gives nothing.")).toBeVisible();
  await dialog(page).getByRole("button", { name: "Share main.sales with data-eng too" }).click();
  await expect(dialog(page).getByText("so this share gives nothing")).toHaveCount(0);
  expect(writes).toEqual([{ method: "POST", object: SCHEMA, grantee: ENG.id, verbs: ["USE"], expires_at: null }]);
});

test("a parent the caller does not manage is not offered", async ({ page }) => {
  await open(
    page,
    { [TABLE]: view(ENG) },
    { manages: (o) => o === TABLE, warnings: () => [{ code: "parent_not_visible", grantee: ENG }] },
  );
  await expect(dialog(page).getByText("data-eng cannot open what holds this")).toBeVisible();
  await expect(dialog(page).getByRole("button", { name: /too$/ })).toHaveCount(0);
});

test("more than 50 people come in pages, with a search", async ({ page }) => {
  const people = Array.from({ length: 60 }, (_, i) =>
    row({ kind: "person", id: `usr_${i}`, name: `Person ${String(i).padStart(2, "0")}` }, "READ"),
  );
  await open(page, { [TABLE]: people });
  await expect(dialog(page).getByText("1 to 50 of 60")).toBeVisible();
  await dialog(page).getByRole("button", { name: "Next" }).click();
  await expect(level(page, "Person 59")).toBeVisible();
  await dialog(page).getByRole("searchbox", { name: "Search people with access" }).fill("person 07");
  await expect(level(page, "Person 07")).toBeVisible();
  await expect(level(page, "Person 59")).toHaveCount(0);
});

test("Copy link leaves the open dialog out of the address, and shows it without a clipboard", async ({ page }) => {
  await open(page, {}, { query: "?kind=table&share=1" });
  await page.evaluate(() => {
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText: (text: string) => ((document.title = text), Promise.resolve()) },
      configurable: true,
    });
  });
  await dialog(page).getByRole("button", { name: "Copy link" }).click();
  await expect(dialog(page).getByText("Link copied")).toBeAttached();
  expect(await page.title()).toMatch(new RegExp(`^http.*${PAGE}\\?kind=table$`));
  await page.evaluate(() =>
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText: () => Promise.reject(new Error("denied")) },
      configurable: true,
    }),
  );
  await dialog(page).getByRole("button", { name: "Copy link" }).click();
  await expect(dialog(page).getByLabel("The link could not be copied.")).toHaveValue(/\/order\?kind=table$/);
});

test("Copy link in the page's menu shows the address where the browser has no clipboard", async ({ page }) => {
  await open(page, {}, { query: "?kind=table" });
  await page.evaluate(() => Object.defineProperty(navigator, "clipboard", { value: undefined, configurable: true }));
  await page.getByRole("button", { name: /^More actions/ }).click();
  await page.getByRole("menuitem", { name: "Copy link" }).click();
  await expect(page.getByRole("main").getByLabel("The link could not be copied.")).toHaveValue(/\/order\?kind=table$/);
});

test("Copy name says it when the browser has no clipboard", async ({ page }) => {
  await open(page, {}, { query: "?kind=table" });
  await page.evaluate(() => Object.defineProperty(navigator, "clipboard", { value: undefined, configurable: true }));
  await page.getByRole("button", { name: /^More actions/ }).click();
  await page.getByRole("menuitem", { name: "Copy name" }).click();
  const name = page.getByRole("main").getByRole("alert").getByLabel("The name could not be copied. Copy it from here:");
  await expect(name).toHaveValue("main.sales.order");
});

for (const [several, words] of [
  [false, "from the workspace"],
  [true, "from acme"],
] as const) {
  test(`access given on the workspace is ${words} with ${several ? "two workspaces" : "one"}`, async ({ page }) => {
    const items = several ? WORKSPACES.items : [WORKSPACE];
    await open(
      page,
      { [TABLE]: [row(ENG, "READ", { inherited_from: `workspace/${WORKSPACE.id}` })] },
      { overrides: { "GET /api/v1/org/workspaces": { json: { items } } } },
    );
    await expect(dialog(page).getByText(words)).toBeVisible();
  });
}

test("the dialog passes axe and fits a phone", async ({ page }) => {
  await open(page, {
    [TABLE]: [
      row(ENG, "READ"),
      row(ANALYTICS, "READ", { inherited_from: SCHEMA }),
      row(ASHA, "MANAGE", { role: "admin" }),
    ],
  });
  await expect(dialog(page).getByText("Access from elsewhere")).toBeVisible();
  await dialog(page).getByText("What each level allows").click();
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
  await page.setViewportSize({ width: 390, height: 800 });
  expect(await dialog(page).evaluate((d) => d.scrollWidth <= d.clientWidth)).toBe(true);
});

const given = (id: string, object: string, name: string, verb: string, by = ref("Meera Kapoor")) => ({
  id,
  object,
  name,
  verb,
  kind: "",
  grantee: ENG,
  granted_by: by,
  granted_at: "2026-11-20T09:00:00Z",
});

async function list(page: Page, which: "with" | "by", answers: Overrides[string], query = "") {
  await page.clock.install({ time: new Date(NOW) });
  const stubs = await stubApi(page, { [`GET ${W}/shared`]: answers });
  await page.goto(`/w/acme/files/shared-${which}-me${query}`);
  await stubs.settled();
  return stubs;
}
const asked = (stubs: Awaited<ReturnType<typeof list>>) =>
  stubs.sent.filter((s) => s.path === `${W}/shared`).map((s) => new URL(s.request.url()).search);

test("Shared with me lists an object once with its level, and reads on", async ({ page }) => {
  const stubs = await list(page, "with", [
    {
      json: {
        items: [
          given("g1", TABLE, "main.sales.order", "READ"),
          given("g2", TABLE, "main.sales.order", "WRITE"),
          given("g3", "secret/sec_1", "smtp", "READ"),
        ],
        next_page_token: "p2",
      },
    },
    { json: { items: [given("g4", "volume/vol_1", "main.raw.landing", "READ")], truncated: true } },
  ]);
  const rows = page.getByRole("row");
  await expect(rows).toHaveCount(3);
  // Not all is loaded, so the level may still go up; the share is a team's, so the team is named.
  await expect(rows.nth(1)).toContainText("Can edit, or more");
  await expect(rows.nth(1)).toContainText("Meera Kapoor");
  await expect(rows.nth(1)).toContainText("for data-eng");
  await expect(page.getByRole("link", { name: "main.sales.order" })).toHaveAttribute(
    "href",
    "/w/acme/catalog/main/sales/order?kind=table",
  );
  await expect(page.getByRole("link", { name: "smtp" })).toHaveCount(0);
  await page.getByRole("button", { name: "Show more" }).click();
  await expect(rows).toHaveCount(4);
  await expect(page.getByText("There may be more")).toBeVisible();
  expect(asked(stubs)).toEqual(["?direction=with_me", "?direction=with_me&page_token=p2"]);
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
});

test("Shared by me filters by kind and names who has it", async ({ page }) => {
  const stubs = await list(page, "by", [
    { json: { items: [given("g1", TABLE, "main.sales.order", "READ", ASHA)] } },
    { json: { items: [] } },
  ]);
  await expect(page.getByRole("row").nth(1)).toContainText("data-eng");
  await expect(page.getByRole("row").nth(1)).not.toContainText("or more");
  await page.getByRole("combobox", { name: "Kind" }).selectOption("volume");
  await expect(page.getByText("Nothing of this kind")).toBeVisible();
  await expect(page).toHaveURL(/shared-by-me\?kind=volume$/);
  expect(asked(stubs)).toEqual(["?direction=by_me", "?direction=by_me&kind=volume"]);
});

test("on a phone a share is two lines, and the kind filter opens with one button", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 800 });
  await list(page, "by", { json: { items: [given("g1", TABLE, "main.sales.order", "READ", ASHA)] } }, "?kind=table");
  const row = page.getByRole("region", { name: "Shared by me" }).locator("tbody tr");
  await expect(row).toContainText("data-eng");
  expect((await row.boundingBox())?.height).toBeLessThan(90);
  const kind = page.getByRole("combobox", { name: "Kind" });
  await expect(kind).toBeHidden();
  await page.getByRole("button", { name: "Filters (1)" }).click();
  await expect(kind).toHaveValue("table");
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(360);
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
});

test("a list in parts says so of an access without a level; a share that ends leaves the list", async ({ page }) => {
  const soon = new Date(Date.parse(NOW) + 5 * 60_000).toISOString();
  await list(page, "with", {
    json: {
      items: [
        { ...given("g1", TABLE, "main.sales.order", "READ"), expires_at: soon },
        given("g2", "table/tbl_2", "main.sales.refund", "WRITE"),
      ],
      next_page_token: "p2",
    },
  });
  await expect(page.getByRole("row", { name: "main.sales.refund" })).toContainText("WRITE, or more");
  await expect(page.getByRole("row", { name: "main.sales.order" })).toBeVisible();
  await page.clock.fastForward("06:00");
  await expect(page.getByRole("row", { name: "main.sales.order" })).toHaveCount(0);
  await expect(page.getByRole("row", { name: "main.sales.refund" })).toBeVisible();
});

test("the shared lists are tabs of one page, with its help and the way back to Files", async ({ page }) => {
  await list(page, "with", { json: { items: [] } });
  await expect(page.getByRole("heading", { level: 1, name: "Shared", exact: true })).toBeVisible();
  const withMe = page.getByRole("link", { name: "Shared with me" });
  const byMe = page.getByRole("link", { name: "Shared by me" });
  await expect(withMe).toHaveAttribute("aria-current", "page");
  await expect(byMe).not.toHaveAttribute("aria-current");
  await byMe.click();
  await expect(page).toHaveURL(/\/files\/shared-by-me$/);
  await expect(byMe).toHaveAttribute("aria-current", "page");
  await expect(withMe).not.toHaveAttribute("aria-current");
  await expect(page).toHaveTitle(/^Shared by me/);
  await page.getByRole("button", { name: "Help: Shared" }).click();
  await expect(page.getByText("Everything in this workspace that you shared")).toBeVisible();
  await expect(page.getByRole("main").getByRole("link", { name: "Files", exact: true })).toHaveAttribute(
    "href",
    "/w/acme/files",
  );
});

test("an empty list says what will be there", async ({ page }) => {
  await list(page, "with", { json: { items: [] } });
  await expect(page.getByText("Nothing is shared with you")).toBeVisible();
});
