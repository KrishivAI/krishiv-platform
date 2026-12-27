// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Branch a table or the whole workspace and discard the branch, against stubs of the draft
// shapes (api/openapi.stub.json).
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { lookedUp, NOW, OBJECT_ORDER, stubApi, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const B = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/branches";
const days = (n: number) => new Date(Date.parse(NOW) + n * 86_400_000).toISOString();
const DEV = {
  id: "brn_dev",
  name: "dev",
  scope: "workspace",
  state: "live",
  created_by: "usr_asha",
  created_at: NOW,
  expires_at: days(14),
  warehouse: "acme@dev/<catalog>",
};
const FIX = {
  ...DEV,
  id: "brn_fix",
  name: "fix-42",
  scope: "table",
  table_id: "tbl_order",
  table_name: "main.sales.order",
  warehouse: "acme@fix-42/<catalog>",
};
/** The server's shape: `code` is one of a few words, and `class` names the refusal. */
const refusal = (status: number, code: string, name?: string) => ({
  status,
  json: { error: { code, message: code, support_id: `stub-${status}`, ...(name ? { class: name } : {}) } },
});
const OPERATION = {
  id: "op_01jde6x3rgf8xsrbaebxn7q34x",
  kind: "branch.discard",
  state: "running",
  target: { type: "branch", id: "brn_fix" },
  created_at: NOW,
};

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}
const rows = (page: Page) => page.getByRole("table", { name: "Branches" }).locator("tbody").getByRole("row");
/** Opens "New branch" and gives back its dialog. */
async function newBranch(page: Page) {
  await page.getByRole("button", { name: "New branch" }).click();
  const dialog = page.getByRole("dialog", { name: "New branch" });
  await expect(dialog).toBeVisible();
  return dialog;
}
/** Opens the "…" menu of a branch and gives back the menu. */
async function menuOf(page: Page, name: string) {
  await page.getByRole("button", { name: `More actions: ${name}` }).click();
  return page.getByRole("menu");
}

test("branch a table from its page, then discard the branch", async ({ page }) => {
  test.slow(); // the form, the menu and the dialog are each measured at every size
  const state = { items: [DEV] as object[] };
  const stubs = await open(page, "/w/acme/catalog/main/sales/order?tab=branches", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": {
      json: { items: [{ id: "tbl_order", kind: "table", full_name: "main.sales.order" }] },
    },
    [`GET ${B}`]: { json: state },
    [`POST ${B}`]: { status: 201, json: FIX },
    [`DELETE ${B}/brn_fix`]: { status: 202, json: OPERATION },
  });
  await expect(rows(page)).toHaveCount(1);
  const read = stubs.sent.find((s) => s.method === "GET" && s.path === B);
  expect(new URL(read?.request.url() ?? "").searchParams.get("table")).toBe("tbl_order");

  state.items = [DEV, FIX];
  const form = await newBranch(page);
  // Typed first: the form and what is in it stay while the window changes its size.
  await page.getByLabel("Branch name").fill("fix-42");
  await fitsEverywhere(page, form, { modal: true });
  await page.getByLabel("Days to keep it").fill("2");
  await page.getByRole("button", { name: "Create branch" }).click();
  await expect(page.getByText("Branch fix-42 is ready.")).toBeVisible();
  const made = stubs.sent.find((s) => s.method === "POST" && s.path === B);
  expect(made?.request.headers()["idempotency-key"]).toBeTruthy();
  expect(made?.request.postDataJSON()).toEqual({
    name: "fix-42",
    scope: "table",
    table: "tbl_order",
    expires_at: days(2),
  });
  const fix = rows(page).filter({ hasText: "fix-42" });
  await expect(fix).toContainText("main.sales.order");
  await expect(fix).toContainText("acme@fix-42/<catalog>");

  const menu = await menuOf(page, "fix-42");
  await fitsEverywhere(page, menu);
  await menu.getByRole("menuitem", { name: "Discard" }).click();
  const dialog = page.getByRole("dialog");
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("what was written on it is lost");
  await expect(dialog).not.toContainText("branch of all tables");
  state.items = [DEV, { ...FIX, state: "discarding" }];
  await dialog.getByRole("button", { name: "Discard branch" }).click();
  await expect(page.getByText("Branch fix-42 is being discarded.")).toBeVisible();
  await expect(fix).toContainText("Discarding");
  await expect(page.getByRole("button", { name: "More actions: fix-42" })).toHaveCount(0);
});

test("a workspace branch: the explorer's link, scope and the default life", async ({ page }) => {
  const stubs = await open(page, "/w/acme/catalog", {
    [`GET ${B}`]: { json: { items: [] } },
    [`POST ${B}`]: { status: 201, json: DEV },
  });
  await page.getByRole("button", { name: "More actions: Catalog" }).click();
  await page.getByRole("menuitem", { name: "Branches" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Branches");
  await expect(page.getByText("No branches yet")).toBeVisible();
  await newBranch(page);
  await page.getByLabel("Branch name").fill("dev");
  await page.getByRole("button", { name: "Create branch" }).click();
  await expect(page.getByText("Branch dev is ready.")).toBeVisible();
  expect(stubs.sent.find((s) => s.method === "POST" && s.path === B)?.request.postDataJSON()).toEqual({
    name: "dev",
    scope: "workspace",
  });
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
});

test("a server without the branch routes has no Branches link in the explorer", async ({ page }) => {
  await open(page, "/w/acme/catalog", { [`GET ${B}`]: refusal(404, "KRISHIV_NOT_FOUND") });
  await page.getByRole("button", { name: "More actions: Catalog" }).click();
  await expect(page.getByRole("menuitem", { name: "Recently deleted" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "Branches" })).toHaveCount(0);
  await expect(page.getByRole("alert")).toHaveCount(0);
});

test("a name or a life the server would refuse is not sent", async ({ page }) => {
  const stubs = await open(page, "/w/acme/catalog/__branches", { [`GET ${B}`]: { json: { items: [] } } });
  await newBranch(page);
  await page.getByLabel("Branch name").fill("main");
  await page.getByLabel("Days to keep it").fill("91");
  await page.getByRole("button", { name: "Create branch" }).click();
  await expect(page.getByText("This name is reserved.")).toBeVisible();
  await expect(page.getByText("Enter a whole number from 1 to 90.")).toBeVisible();
  await expect(page.getByLabel("Branch name")).toBeFocused();
  expect(stubs.sent.some((s) => s.method === "POST" && s.path === B)).toBe(false);
});

for (const [why, answer, text] of [
  ["the name is taken", refusal(409, "conflict", "KRISHIV_BRANCH_EXISTS"), "A branch with this name exists."],
  ["the workspace is full", refusal(409, "conflict", "KRISHIV_TOO_MANY_BRANCHES"), "as many branches as it can hold"],
  ["the name is reserved", refusal(400, "invalid_request", "KRISHIV_NAME_RESERVED"), "This name is reserved."],
  ["the right is missing", refusal(403, "forbidden"), "You cannot create a branch of the whole workspace."],
] as const)
  test(`a create says why when ${why}`, async ({ page }) => {
    await open(page, "/w/acme/catalog/__branches", { [`GET ${B}`]: { json: { items: [] } }, [`POST ${B}`]: answer });
    const form = await newBranch(page);
    await page.getByLabel("Branch name").fill("dev");
    await page.getByRole("button", { name: "Create branch" }).click();
    await expect(form.getByText(text)).toBeVisible();
    await expect(page.getByLabel("Branch name")).toHaveValue("dev");
  });

test("a table's tab says that a workspace branch ends for every table, and that a branch is past its end", async ({
  page,
}) => {
  await open(page, "/w/acme/catalog/main/sales/order?tab=branches", {
    ...lookedUp("tbl_order", "table", "main.sales.order"),
    [`GET ${B}`]: { json: { items: [DEV, { ...FIX, expires_at: days(-1) }] } },
  });
  await expect(rows(page).filter({ hasText: "All tables" })).toContainText(/Dec/);
  await expect(rows(page).filter({ hasText: "fix-42" })).toContainText(/Ended .*, removed soon/);
  await (await menuOf(page, "dev")).getByRole("menuitem", { name: "Discard" }).click();
  await expect(page.getByRole("dialog")).toContainText("It ends for every one of them.");
});

test("a table that is not managed has no Branches tab", async ({ page }) => {
  await open(page, "/w/acme/catalog/main/sales/order?tab=branches", {
    ...lookedUp("tbl_order", "table", "main.sales.order"),
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_order": {
      json: { ...OBJECT_ORDER, details: { format: "parquet", managed: false } },
    },
  });
  await expect(
    page.getByRole("navigation", { name: "Object pages" }).getByRole("link", { name: "History" }),
  ).toBeVisible();
  await expect(
    page.getByRole("navigation", { name: "Object pages" }).getByRole("link", { name: "Branches" }),
  ).toHaveCount(0);
});

test("a discard by someone else is refused, and the branch stays", async ({ page }) => {
  await open(page, "/w/acme/catalog/__branches", {
    [`GET ${B}`]: { json: { items: [DEV] } },
    [`DELETE ${B}/brn_dev`]: refusal(403, "forbidden"),
  });
  await (await menuOf(page, "dev")).getByRole("menuitem", { name: "Discard" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Discard branch" }).click();
  await expect(page.getByRole("alert")).toContainText("Only the person who created dev or an admin");
  await expect(rows(page)).toHaveCount(1);
});

test("a failed Show more keeps the branches, and Retry reads only the next page", async ({ page }) => {
  await open(page, "/w/acme/catalog/__branches", { [`GET ${B}`]: { json: { items: [] } } });
  // The first load ends before the reads are counted.
  await expect(page.getByText("No branches yet")).toBeVisible();
  const tokens: (string | null)[] = [];
  await page.route(`**${B}?*`, (route) => {
    const token = new URL(route.request().url()).searchParams.get("page_token");
    tokens.push(token);
    if (token === null) return route.fulfill({ json: { items: [DEV], next_page_token: "p2" } });
    // A 4xx: the client does not retry it by itself.
    if (tokens.filter((t) => t === "p2").length === 1) return route.fulfill(refusal(410, "gone"));
    return route.fulfill({ json: { items: [FIX] } });
  });
  await page.reload();
  await page.getByRole("button", { name: "Show more" }).click();
  await expect(page.getByRole("alert")).toBeVisible();
  await expect(rows(page)).toHaveCount(1);
  await page.getByRole("alert").getByRole("button", { name: "Try again" }).click();
  await expect(rows(page)).toHaveCount(2);
  await expect(page.getByRole("alert")).toHaveCount(0);
  expect(tokens).toEqual([null, "p2", "p2"]);
});
