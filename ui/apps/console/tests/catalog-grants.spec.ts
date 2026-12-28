// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The single permissions of an object, on its Access tab.
import { expect, test, type Page } from "@playwright/test";
import { GRANTS, NOW, stubApi, WS_MEMBERS, type Overrides } from "./stubs";
import { open, tab, ORDER_PAGE, LOOKUP, lookupOf } from "./catalog-page";

test.describe("Catalog explorer and object pages", () => {
  const memberId = (name: string) => WS_MEMBERS.items.find((mb) => mb.name === name)?.id ?? name;

  const GRANTS_API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/grants";

  const EXPLAIN_API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain";

  const MANAGER = { [`POST ${EXPLAIN_API}`]: { json: { allowed: true, chain: [] } } };

  const sentAt = (stubs: Awaited<ReturnType<typeof open>>, method: string, path: string) =>
    stubs.sent.filter((s) => s.method === method && s.path === path);

  /** Opens the list of the single permissions, which is closed at first. */
  const single = (page: Page) => page.getByText("Permissions one by one").click();

  test("Grants: who holds which verb and where it comes from; a viewer sees no Grants actions", async ({ page }) => {
    const stubs = await open(page, `${ORDER_PAGE}?tab=grants`, { ...LOOKUP, [`GET ${GRANTS_API}`]: { json: GRANTS } });
    await single(page);
    const rows = page.getByRole("region", { name: "Grants on table tbl_order" }).getByRole("row");
    await expect(rows).toHaveCount(4);
    await expect(rows.nth(1).getByRole("cell")).toHaveText([
      "data-eng",
      "write",
      "This object",
      /Dec 31, 2026, 5:00\sPM/,
    ]);
    await expect(rows.nth(2).getByRole("cell")).toHaveText([
      "analytics",
      "read",
      "Inherited from schema main.ops",
      "No end",
    ]);
    await expect(page.getByText("Owned by Asha Rao.")).toBeVisible();
    await expect(page.getByRole("textbox", { name: "Object" })).toHaveCount(0);
    await expect(page.getByRole("button", { name: /Remove|Give access|Change end/ })).toHaveCount(0);
    const grants = sentAt(stubs, "GET", GRANTS_API);
    expect(grants.map((s) => new URL(s.request.url()).searchParams.get("object"))).toEqual(["table/tbl_order"]);
    // MANAGE is asked about the caller itself: no principal, so nothing is recorded.
    // So is READ, for the Query button.
    const asked = sentAt(stubs, "POST", EXPLAIN_API).map((s) => s.request.postDataJSON() as { verb: string });
    expect(asked.sort((a, b) => a.verb.localeCompare(b.verb))).toEqual([
      { verb: "MANAGE", object: "table/tbl_order" },
      { verb: "READ", object: "table/tbl_order" },
    ]);
    await expect(tab(page, "Access")).toHaveAttribute("aria-current", "page");
  });

  test("Grants: a MANAGE question that fails reads as no; the rows still show", async ({ page }) => {
    await open(page, `${ORDER_PAGE}?tab=grants`, {
      ...LOOKUP,
      [`GET ${GRANTS_API}`]: { json: GRANTS },
      [`POST ${EXPLAIN_API}`]: { status: 500, json: { error: { code: "internal", message: "x", support_id: "s" } } },
    });
    const warning = page.getByRole("alert");
    await expect(warning).toContainText("Whether you can change the access is not known");
    await expect(warning.getByRole("button", { name: "Check again" })).toBeVisible();
    await expect(page.getByRole("list", { name: "People with access" })).toContainText("data-eng");
    await single(page);
    await expect(page.getByRole("region", { name: "Grants on table tbl_order" }).getByRole("row")).toHaveCount(4);
    await expect(page.getByRole("button", { name: /Remove|Give access|Change end/ })).toHaveCount(0);
  });

  test("Grants: grant READ to a team, then remove a direct grant after asking", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, { ...LOOKUP, ...MANAGER, [`GET ${GRANTS_API}`]: { json: GRANTS } });
    await tab(page, "Access").click();
    await expect(page).toHaveURL(/\?tab=grants$/);
    await single(page);
    await page.getByRole("button", { name: "Give access" }).click();
    const dialog = page.getByRole("dialog", { name: "Give access to table tbl_order" });
    await dialog.getByRole("combobox", { name: "Grant to" }).selectOption(memberId("analytics"));
    await dialog.getByRole("combobox", { name: "Verb" }).selectOption("READ");
    await dialog.getByRole("button", { name: "Give access" }).click();
    await expect(page.getByRole("status").getByText("Granted read to analytics.")).toBeVisible();
    expect(sentAt(stubs, "POST", GRANTS_API).map((s) => s.request.postDataJSON())).toEqual([
      { object: "table/tbl_order", grantee: memberId("analytics"), verbs: ["READ"] },
    ]);

    await page.getByRole("button", { name: "Remove write from data-eng" }).click();
    await page.getByRole("dialog").getByRole("button", { name: "Remove" }).click();
    await expect(page.getByRole("status").getByText("Removed write from data-eng.")).toBeVisible();
    expect(sentAt(stubs, "DELETE", GRANTS_API).map((s) => s.request.postDataJSON())).toEqual([
      { object: "table/tbl_order", grantee: memberId("data-eng"), verbs: ["WRITE"] },
    ]);
    // Inherited and role rows are not removed here.
    await expect(page.getByRole("button", { name: /^Remove (read|manage)/ })).toHaveCount(0);
  });

  test("a time-bound grant: the Grants tab shows its end and drops it after", async ({ page }) => {
    const ends = new Date(Date.parse(NOW) + 5 * 60_000).toISOString();
    const [first, ...rest] = GRANTS.items;
    const overrides: Overrides = {
      ...LOOKUP,
      ...MANAGER,
      [`GET ${GRANTS_API}`]: { json: { ...GRANTS, items: [{ ...first, expires_at: ends }, ...rest] } },
    };
    await page.clock.install({ time: new Date(NOW) });
    const stubs = await stubApi(page, overrides);
    await page.goto(`${ORDER_PAGE}?tab=grants`);
    await stubs.settled();
    await single(page);
    const rows = page.getByRole("region", { name: "Grants on table tbl_order" }).getByRole("row");
    const change = page.getByRole("button", { name: "Change end of write for data-eng" });
    await expect(rows.nth(1).getByRole("cell").nth(3)).toHaveText(/^Nov 28, 2026, 5:46\sPM\s*Change end$/);
    await expect(change).toBeVisible();

    // Past its end by this clock: the row says so and the server is asked; the row stays while the server has it.
    const before = sentAt(stubs, "GET", GRANTS_API).length;
    await page.clock.runFor(6 * 60_000);
    await expect(rows.nth(1).getByRole("cell").nth(3)).toHaveText(/^Ended Nov 28, 2026, 5:46\sPM\s*$/);
    await expect(change).toHaveCount(0);
    await expect.poll(() => sentAt(stubs, "GET", GRANTS_API).length).toBeGreaterThan(before);
    overrides[`GET ${GRANTS_API}`] = { json: { ...GRANTS, items: rest } };
    await page.clock.runFor(60_000);
    await expect(rows).toHaveCount(3);
    await expect(rows.filter({ hasText: "data-eng" })).toHaveCount(0);
  });

  test("a schema page lists its grants on their own tab, by the schema's id", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/main/sales?tab=grants", {
      ...lookupOf("sch_sales", "schema", "main.sales"),
      [`GET ${GRANTS_API}`]: { json: { items: [], warnings: [] } },
    });
    await expect(tab(page, "Access")).toHaveAttribute("aria-current", "page");
    await single(page);
    await expect(page.getByText("No grants to show on this object.")).toBeVisible();
    const grants = sentAt(stubs, "GET", GRANTS_API);
    expect(grants.map((s) => new URL(s.request.url()).searchParams.get("object"))).toEqual(["schema/sch_sales"]);
  });
});
