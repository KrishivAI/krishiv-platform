// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the data table does on its example pages; that each one fits every screen is in `parts.spec.ts`.
import { expect, test, type Page } from "@playwright/test";

const names = (page: Page) => page.locator("tbody td.lead");
const header = (page: Page, name: string) => page.getByRole("columnheader", { name });

test("a press on a header sorts, a second one turns it around, and the address keeps it", async ({ page }) => {
  await page.goto("/table-few");
  await expect(header(page, "Name")).toHaveAttribute("aria-sort", "none");
  await header(page, "Name").getByRole("button").click();
  await expect(names(page)).toHaveText(["Billing", "customers", "events 2", "events 10", "orders"]);
  await expect(page).toHaveURL("/table-few?sort=name");
  await header(page, "Name").getByRole("button").press("Enter");
  await expect(names(page)).toHaveText(["orders", "events 10", "events 2", "customers", "Billing"]);
  await expect(header(page, "Name")).toHaveAttribute("aria-sort", "descending");
  await page.reload();
  await expect(names(page).first()).toHaveText("orders");
  await expect(header(page, "Name")).toHaveAttribute("aria-sort", "descending");
});

test("dates start with the newest, and a row without a value stands last both ways", async ({ page }) => {
  await page.goto("/table-few");
  await header(page, "Last run").getByRole("button").click();
  await expect(page).toHaveURL("/table-few?sort=-ago");
  await expect(names(page)).toHaveText(["orders", "events 2", "Billing", "events 10", "customers"]);
  await header(page, "Last run").getByRole("button").click();
  await expect(names(page)).toHaveText(["events 10", "Billing", "events 2", "orders", "customers"]);
});

test("a phone sorts from a menu, and its hidden headers are not reached with the keyboard", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/table-few");
  await page.getByRole("button", { name: "Sort" }).press("Enter");
  await page.getByRole("menuitemradio", { name: "Name, descending" }).press("Enter");
  await expect(names(page).first()).toHaveText("orders");
  await expect(page).toHaveURL("/table-few?sort=-name");
  await page.getByRole("button", { name: "Sort" }).focus();
  await page.keyboard.press("Tab");
  await expect(page.getByRole("region", { name: "Jobs" })).toBeFocused();
  await page.keyboard.press("Tab");
  await expect(names(page).first().getByRole("link")).toBeFocused();
});

test("a list read a page at a time does not sort, and the focus stays when the last page is here", async ({ page }) => {
  await page.goto("/table-pages?sort=name");
  await expect(names(page)).toHaveText(["orders", "Billing", "customers"]);
  await expect(page.locator("thead button")).toHaveCount(0);
  const more = page.getByRole("button", { name: "Show more" });
  await more.press("Enter");
  await expect(page.getByRole("status")).toHaveText("6 rows shown");
  await expect(more).toBeFocused();
  await more.press("Enter");
  await expect(names(page)).toHaveCount(9);
  await expect(more).toHaveCount(0);
  await expect(page.getByRole("region", { name: "Jobs" })).toBeFocused();
});

test("a first page without rows can be read on, and is not shown as loading or empty", async ({ page }) => {
  await page.goto("/table-pages-none-yet");
  await expect(page.getByRole("status")).toHaveText("0 rows shown");
  await expect(page.getByText("No jobs yet.")).toHaveCount(0);
  await expect(page.getByRole("table")).toHaveCount(0);
  const more = page.getByRole("button", { name: "Show more" });
  await more.press("Enter");
  await expect(names(page)).toHaveText(["orders", "Billing", "customers"]);
  await expect(more).toBeFocused();
});

test("the server's order is asked for and not changed", async ({ page }) => {
  await page.goto("/table-server-sort");
  await expect(header(page, "Name")).toHaveAttribute("aria-sort", "ascending");
  await expect(names(page)).toHaveText(["archive", "Billing", "customers", "events 2"]);
  await expect(header(page, "State").getByRole("button")).toHaveCount(0);
  await header(page, "Name").getByRole("button").click();
  await expect(names(page)).toHaveText(["visits", "stock", "returns", "orders"]);
  await header(page, "Name").getByRole("button").click();
  await expect(page).toHaveURL("/table-server-sort");
});

test("loading, empty and the first error stand in the table's place", async ({ page }) => {
  await page.goto("/table-loading");
  await expect(page.getByRole("status")).toBeVisible();
  await expect(page.getByRole("table")).toHaveCount(0);
  await page.goto("/table-empty");
  await expect(page.getByRole("button", { name: "Create job" })).toBeVisible();
  await expect(page.getByRole("table")).toHaveCount(0);
  await page.goto("/table-error");
  await expect(page.getByRole("alert")).toBeVisible();
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(names(page)).toHaveCount(3);
});

test("no match is told from empty, and clearing the filter brings the rows back", async ({ page }) => {
  await page.goto("/table-no-match");
  await expect(page.getByRole("heading", { name: "No match" })).toBeVisible();
  await expect(page.getByText("No jobs yet.")).toHaveCount(0);
  await page.getByRole("button", { name: "Clear filters" }).press("Enter");
  await expect(names(page)).toHaveCount(5);
  await expect(page.getByRole("region", { name: "Jobs" })).toBeFocused();
});

test("an error on a later page keeps the rows", async ({ page }) => {
  await page.goto("/table-error-later");
  await expect(names(page)).toHaveCount(3);
  await page.getByRole("alert").getByRole("button", { name: "Try again" }).click();
  await expect(names(page)).toHaveCount(6);
  await expect(page.getByRole("alert")).toHaveCount(0);
});

test("chosen columns are kept, and the usual ones come back", async ({ page }) => {
  await page.goto("/table-columns");
  const all = page.getByRole("columnheader");
  await expect(all).toHaveText(["Name", "State", "Owner", "Last run", "Runs"]);
  await page.getByRole("button", { name: "Columns" }).click();
  await expect(page.getByRole("menuitemcheckbox", { name: "Name" })).toHaveCount(0);
  await page.getByRole("menuitemcheckbox", { name: "Compute" }).click();
  await page.getByRole("menuitemcheckbox", { name: "Owner" }).click();
  await expect(all).toHaveText(["Name", "State", "Last run", "Runs", "Compute"]);
  await page.reload();
  await expect(all).toHaveText(["Name", "State", "Last run", "Runs", "Compute"]);
  await page.getByRole("button", { name: "Columns" }).click();
  await page.getByRole("menuitem", { name: "Back to the usual columns" }).click();
  await expect(all).toHaveText(["Name", "State", "Owner", "Last run", "Runs"]);
});

test("a press anywhere on the row opens it, but not one on its menu", async ({ page }) => {
  await page.goto("/table-long");
  await page.getByRole("button", { name: "More actions: long-1" }).click();
  await page.getByRole("menuitem", { name: "Run now" }).click();
  await expect(page.getByRole("status")).toHaveText("Run long-1");
  await expect(page).toHaveURL("/table-long");
  // The name's link covers the row, so the press goes to the place on the screen and not to the cell's own element.
  const cell = await page.getByRole("cell", { name: "international reporting" }).boundingBox();
  if (!cell) throw new Error("the owner's cell is not drawn");
  await page.mouse.click(cell.x + cell.width / 2, cell.y + cell.height / 2);
  await expect(page).toHaveURL("/table-long?open=long-1");
});

test("a person who may only read sees no column for actions", async ({ page }) => {
  await page.goto("/table-read-only");
  await expect(names(page)).toHaveCount(5);
  await expect(page.getByRole("columnheader", { name: "Actions" })).toHaveCount(0);
});
