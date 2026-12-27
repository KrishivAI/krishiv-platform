// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The certification of a table: what its page says, and who may change it.
import { expect, test, type Page } from "@playwright/test";
import { OBJECT_ORDER, TAGS } from "./stubs";
import { fitsEverywhere } from "./widths";
import { open, at, refusal, ORDER_PAGE, LOOKUP } from "./catalog-page";

test.describe("Catalog explorer and object pages", () => {
  const certified = (more: object) => ({
    ...LOOKUP,
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/certifications": {
      json: {
        items: [
          {
            id: "crt_1",
            object: "table/tbl_order",
            name: "main.sales.order",
            status: "certified",
            note: "Checked against the ledger every night.",
            certified_by: { kind: "user", id: "usr_asha", name: "Asha Rao" },
            certified_at: at(-24),
            ...more,
          },
        ],
      },
    },
  });

  test("a certified table says so beside its kind, and who certified it and why", async ({ page }) => {
    await open(page, ORDER_PAGE, certified({}));
    const main = page.getByRole("main");
    await expect(main.locator(".k-badge", { hasText: /^Certified$/ })).toBeVisible();
    await expect(main.locator(".k-callout--ok")).toContainText("Certified by Asha Rao on");
    await expect(main.locator(".k-callout--ok")).toContainText("Checked against the ledger every night.");
  });

  test("a table that changed after it was certified says that it did", async ({ page }) => {
    await open(page, ORDER_PAGE, certified({ changed_since: at(-2) }));
    const main = page.getByRole("main");
    await expect(main.locator(".k-badge", { hasText: "Certified, then changed" })).toBeVisible();
    await expect(main.locator(".k-callout--warn")).toContainText("It changed after that, on");
  });

  test("a deprecated table links to what to use in place of it", async ({ page }) => {
    await open(page, ORDER_PAGE, {
      ...certified({ status: "deprecated", note: "Replaced.", replacement: "table/tbl_order2" }),
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_order2": {
        json: { ...OBJECT_ORDER, id: "tbl_order2", name: "order2", full_name: "main.sales.order2" },
      },
    });
    const main = page.getByRole("main");
    await expect(main.locator(".k-badge", { hasText: /^Deprecated$/ })).toBeVisible();
    await expect(main.getByRole("link", { name: "main.sales.order2" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/main/sales/order2",
    );
  });

  test("a table without a certification, or one that cannot be read, says nothing of it", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, {
      ...LOOKUP,
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/certifications": refusal(403, "permission_denied"),
    });
    await expect(page.getByText("One row per order.")).toBeVisible();
    await expect.poll(() => stubs.sent.filter((s) => s.path.endsWith("/certifications")).length).toBeGreaterThan(0);
    await stubs.idle();
    await expect(page.getByRole("main")).not.toContainText(/Certified|Deprecated/);
  });

  const CERTIFY_API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/table/tbl_order/certification";
  /** The person may write the tag that certifying needs. */

  const mayCertify = {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/tags": {
      json: { items: [{ ...TAGS.items[0], id: "tag_cert", key: "krishiv.certification" }] },
    },
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain": { json: { allowed: true, chain: [] } },
  };

  const certifyMenu = async (page: Page) => {
    await page.getByRole("button", { name: "More actions: main.sales.order" }).click();
    return page.getByRole("menuitem", { name: "Certify or deprecate" });
  };

  test("a person who may certify deprecates a table and names what to use instead", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, {
      ...certified({}),
      ...mayCertify,
      [`PUT ${CERTIFY_API}`]: { json: { id: "crt_1", object: "table/tbl_order", status: "deprecated" } },
    });
    await stubs.idle();
    await (await certifyMenu(page)).click();
    const form = page.getByRole("dialog", { name: "Certify or deprecate" });
    await expect(form.getByLabel("Reason", { exact: true })).toHaveValue("Checked against the ledger every night.");
    await expect(form.getByLabel("Use instead")).toHaveCount(0);
    await form.getByLabel("Status").selectOption("deprecated");
    await form.getByLabel("Use instead").fill("main.sales.order");
    await form.getByLabel("Reason", { exact: true }).fill("Replaced.\nUse the new one.");
    await form.getByRole("button", { name: "Save" }).click();
    await expect(form.getByText("This is the one you are deprecating.")).toBeVisible();
    expect(stubs.sent.filter((s) => s.method === "PUT")).toEqual([]);
    await form.getByLabel("Use instead").fill("");
    await form.getByRole("button", { name: "Save" }).click();
    await expect(form).toBeHidden();
    await expect(page.getByRole("status").filter({ hasText: "Deprecated." })).toHaveCount(1);
    const puts = stubs.sent.filter((s) => s.method === "PUT");
    expect(puts.map((s) => s.path)).toEqual([CERTIFY_API]);
    expect(puts[0]?.request.postDataJSON()).toEqual({ status: "deprecated", note: "Replaced. Use the new one." });
  });

  test("the certify form fits every size, and Neither takes the mark off", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, {
      ...certified({}),
      ...mayCertify,
      [`DELETE ${CERTIFY_API}`]: { status: 204 },
    });
    await stubs.idle();
    await (await certifyMenu(page)).click();
    const form = page.getByRole("dialog", { name: "Certify or deprecate" });
    await form.getByLabel("Status").selectOption("deprecated");
    await fitsEverywhere(page, form, { modal: true });
    await form.getByLabel("Status").selectOption("none");
    await expect(form.getByLabel("Reason", { exact: true })).toHaveCount(0);
    await form.getByRole("button", { name: "Save" }).click();
    await expect(form).toBeHidden();
    expect(stubs.sent.filter((s) => s.method === "DELETE").map((s) => s.path)).toEqual([CERTIFY_API]);
  });

  test("a person who may not certify is not offered it", async ({ page }) => {
    const stubs = await open(page, ORDER_PAGE, {
      ...certified({}),
      ...mayCertify,
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain": { json: { allowed: false, chain: [] } },
    });
    await stubs.idle();
    await expect(await certifyMenu(page)).toHaveCount(0);
    await expect(page.getByRole("menuitem", { name: "Copy name" })).toBeVisible();
  });
});
