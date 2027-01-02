// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Access tab: the same on the page of every object that takes grants, and a dialog for a secret, which has no page.
// A kind the server takes no grants for has neither the tab nor a Share button.
import { expect, test, type Page } from "@playwright/test";
import { SECRETS_SERVED } from "../src/lib/secrets/served";
import { alertPages, LATE_PAGE } from "./alerts-stubs";
import { LOOKUP, ORDER_PAGE } from "./catalog-page";
import { SALES_PAGE, salesPage } from "./dashboards-stubs";
import { CRM, EXTERNAL, FOREIGN, GRANTS, NOW, SECRETS, stubApi, type Overrides, VOLUME_PAGE } from "./stubs";
import { fitsEverywhere } from "./widths";

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const EXPLAIN = `POST ${W}/access:explain`;
const MANAGER: Overrides = { [EXPLAIN]: { json: { allowed: true, chain: [] } } };
const SHARED: Overrides = { [`GET ${W}/grants`]: { json: GRANTS } };

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, { ...SHARED, ...overrides });
  await page.goto(path);
  await stubs.settled();
  return stubs;
}
/** The tab: a link on most pages, a tab in the row of a compute's page, a link in the settings beside a job. */
const accessTab = (page: Page) => {
  const main = page.getByRole("main");
  const name = { name: "Access", exact: true };
  const beside = page.getByRole("complementary", { name: "Settings" }).getByRole("link", { name: "See who" });
  return main.getByRole("link", name).or(main.getByRole("tab", name)).or(beside);
};
const people = (page: Page) => page.getByRole("list", { name: "People with access" });
const elsewhere = (page: Page) => page.getByRole("list", { name: "Access from elsewhere" });

/** What the grants were asked for. */
const askedFor = (stubs: Awaited<ReturnType<typeof open>>) => [
  ...new Set(
    stubs.sent
      .filter((s) => s.method === "GET" && s.path === `${W}/grants`)
      .map((s) => new URL(s.request.url()).searchParams.get("object")),
  ),
];

/** Every page whose object takes grants, with the object its tab asks about. */
const PAGES: { what: string; path: string; object: string | RegExp; overrides?: Overrides }[] = [
  { what: "a table", path: ORDER_PAGE, object: "table/tbl_order", overrides: LOOKUP },
  { what: "a compute", path: "/w/acme/computes/etl-m", object: "compute/cmp-1" },
  { what: "a job", path: "/w/acme/jobs/daily_device_stats", object: /^job\// },
  { what: "a volume", path: "/w/acme/catalog/main/raw/landing", object: /^volume\//, overrides: VOLUME_PAGE },
  {
    what: "a connection",
    path: "/w/acme/catalog/__connections/con_crm",
    object: "connection/con_crm",
    overrides: EXTERNAL,
  },
  {
    what: "an external database",
    path: "/w/acme/catalog/__database/crm",
    object: `foreign_catalog/${FOREIGN.id}`,
    overrides: CRM,
  },
  { what: "a tag", path: "/w/acme/settings/tags/tag_level", object: "tag/tag_level" },
];

for (const { what, path, object, overrides } of PAGES) {
  test(`${what}: a viewer reads who has access, and whoever manages it changes it`, async ({ page }) => {
    const stubs = await open(page, path, overrides);
    await accessTab(page).click();
    await expect(people(page)).toContainText("data-eng");
    await expect(elsewhere(page)).toContainText("analytics");
    await expect(elsewhere(page)).toContainText("Admin");
    await expect(page.getByRole("main").getByRole("combobox", { name: /^Access of/ })).toHaveCount(0);
    const [asked, ...more] = askedFor(stubs);
    expect(more).toEqual([]);
    expect(asked).toMatch(object instanceof RegExp ? object : new RegExp(`^${object}$`));
    // The address keeps the tab; whoever manages the object gets the Share dialog's panel in it.
    await page.unrouteAll({ behavior: "wait" });
    await open(page, new URL(page.url()).pathname + new URL(page.url()).search, { ...overrides, ...MANAGER });
    await expect(page.getByRole("combobox", { name: "Access of data-eng" })).toBeVisible();
    await expect(page.getByText("What each level allows")).toBeVisible();
  });
}

test("the list: a level in words with its end, a grant no level says as Custom, and where the rest comes from", async ({
  page,
}) => {
  const [write, read, admin] = GRANTS.items;
  const items = [write, { ...read, verb: "MODIFY", source: "direct" }, read, admin];
  await open(page, `${ORDER_PAGE}?tab=grants`, { ...LOOKUP, [`GET ${W}/grants`]: { json: { ...GRANTS, items } } });
  const rows = people(page).getByRole("listitem");
  await expect(rows.filter({ hasText: "Asha Rao" })).toContainText("Owner");
  await expect(rows.filter({ hasText: "data-eng" })).toContainText("until Dec 31, 2026");
  await expect(rows.filter({ hasText: "analytics" })).toContainText("Custom");
  await expect(elsewhere(page).getByRole("listitem").filter({ hasText: "analytics" })).toContainText("from Schema");
});

test("the tab fits every screen size, for a viewer and for whoever manages the object", async ({ page }) => {
  test.slow();
  await open(page, `${ORDER_PAGE}?tab=grants`, LOOKUP);
  await expect(people(page)).toBeVisible();
  await fitsEverywhere(page, page.getByRole("main"));
  await page.unrouteAll({ behavior: "wait" });
  await open(page, `${ORDER_PAGE}?tab=grants`, { ...LOOKUP, ...MANAGER });
  await expect(page.getByRole("combobox", { name: "Access of data-eng" })).toBeVisible();
  await fitsEverywhere(page, page.getByRole("main"));
});

test("a secret: its access is a dialog from the list", async ({ page }) => {
  test.skip(!SECRETS_SERVED, "PG2-g: the secrets routes are not served yet");
  const [secret] = SECRETS.items;
  const stubs = await open(page, "/w/acme/settings/secrets", MANAGER);
  await page.getByRole("button", { name: `More actions: ${secret.full_name}` }).click();
  await page.getByRole("menuitem", { name: "Access" }).click();
  const dialog = page.getByRole("dialog", { name: `Access to ${secret.full_name}` });
  await expect(dialog.getByRole("combobox", { name: "Access of data-eng" })).toBeVisible();
  expect(askedFor(stubs)).toEqual([`secret/${secret.id}`]);
  await fitsEverywhere(page, dialog, { modal: true });
  await dialog.getByRole("button", { name: "Done" }).click();
  await expect(dialog).toHaveCount(0);
});

for (const [what, path, overrides] of [
  ["an alert", LATE_PAGE, alertPages()],
  // A dashboard has it in its "More" menu.
  ["a dashboard", SALES_PAGE, salesPage()],
] as const) {
  test(`${what} takes no grants: its link can be copied, and nothing offers to share it`, async ({ page }) => {
    const stubs = await open(page, path, { ...overrides, ...MANAGER });
    if (path === SALES_PAGE) await page.getByRole("button", { name: "More actions: Sales" }).click();
    await expect(page.getByRole(path === SALES_PAGE ? "menuitem" : "button", { name: "Copy link" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Share", exact: true })).toHaveCount(0);
    await expect(accessTab(page)).toHaveCount(0);
    const asked = stubs.sent.filter((s) => `${s.method} ${s.path}` === EXPLAIN).map((s) => s.request.postData() ?? "");
    expect(asked.filter((body) => body.includes("MANAGE"))).toEqual([]);
  });
}
