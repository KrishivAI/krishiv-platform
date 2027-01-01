// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The list of computes: its filters, Start and Stop, and its pages.
import { expect, test } from "@playwright/test";
import { CAPABILITIES_CREATE_COMPUTE, COMPUTES, NOW, stubApi } from "./stubs";
import { fitsEverywhere } from "./widths";
import { open, tabOf } from "./computes-page";

const asViewer = COMPUTES.items.map((c) => ({ ...c, privileges: ["USE"] }));

const viewer = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes": { json: { items: asViewer } },
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m": { json: asViewer[0] },
};

test("the list shows state, size, load, idle stop and engine, as the wireframe", async ({ page }) => {
  await open(page, "/w/acme/computes");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Computes");
  const rows = page.getByRole("region", { name: "Computes" }).getByRole("row");
  await expect(rows.nth(1)).toContainText(["etl-m"]);
  await expect(rows.nth(1).getByRole("cell")).toHaveText([
    "etl-m",
    "Running",
    "M, 16 vCPU, 64 GiB",
    "1, 1",
    "after 15 min",
    "0.4.0",
    "Stop",
  ]);
  await expect(rows.nth(2).getByRole("cell").nth(4)).toHaveText("in 22 min");
  await expect(rows.nth(3).getByRole("cell").nth(1)).toContainText("Stopped");
  await expect(rows.nth(3).getByRole("cell").nth(1)).toContainText("Someone stopped it");
  await expect(rows.nth(3).getByRole("button", { name: "Start bi" })).toBeVisible();
  // Open edition: no price and no "this month" columns.
  await expect(page.getByRole("columnheader", { name: "Price an hour" })).toHaveCount(0);
  // What a stopped compute costs is in the title's help, not under the list.
  await expect(page.getByText("A stopped compute costs nothing.")).toBeHidden();
  await page.getByRole("button", { name: "Help: Computes" }).click();
  await expect(page.getByText("A stopped compute costs nothing.")).toBeVisible();
  // No CREATE COMPUTE: no New compute.
  await expect(page.getByRole("link", { name: "New compute" })).toHaveCount(0);
});

test("the filters narrow the list and say so when nothing matches", async ({ page }) => {
  await open(page, "/w/acme/computes");
  const grid = page.getByRole("region", { name: "Computes" });
  await page.getByLabel("State").selectOption("stopped");
  await expect(grid.getByRole("link")).toHaveText(["bi"]);
  // The filter is in the address, and the address opens it again.
  await expect(page).toHaveURL(/\/computes\?state=stopped$/);
  await page.reload();
  await expect(grid.getByRole("link")).toHaveText(["bi"]);
  await page.getByLabel("State").selectOption("");
  await page.getByRole("searchbox", { name: "Filter computes by name" }).fill("etl");
  await expect(grid.getByRole("link")).toHaveText(["etl-m"]);
  await page.getByRole("searchbox", { name: "Filter computes by name" }).fill("nope");
  await expect(page.getByRole("heading", { name: "No compute matches" })).toBeVisible();
  await page.getByRole("button", { name: "Clear filters" }).click();
  await expect(grid.getByRole("link")).toHaveCount(3);
  await expect(page).toHaveURL(/\/computes$/);
});

test("coming back to Computes through Settings clears the filters", async ({ page }) => {
  await open(page, "/w/acme/computes");
  const grid = page.getByRole("region", { name: "Computes" });
  await page.getByLabel("State").selectOption("stopped");
  await expect(grid.getByRole("link")).toHaveText(["bi"]);
  await expect(page).toHaveURL(/\?state=stopped$/);
  await page.getByRole("navigation").getByRole("link", { name: "Settings", exact: true }).click();
  await page.getByRole("main").getByRole("link", { name: "Computes", exact: true }).click();
  await expect(grid.getByRole("link")).toHaveCount(3);
  await expect(page.getByLabel("State")).toHaveValue("");
  await expect(page).toHaveURL(/\/computes$/);
});

test("a viewer sees no Stop and no Start (hidden means absent)", async ({ page }) => {
  await open(page, "/w/acme/computes", viewer);
  await expect(page.getByRole("link", { name: "etl-m" })).toBeVisible();
  await expect(page.getByRole("button", { name: /^(Stop|Start)/ })).toHaveCount(0);
  await page.getByRole("link", { name: "etl-m" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("etl-m");
  await expect(page.getByRole("button", { name: /^(Stop|Start)$/ })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "More actions: etl-m" })).toHaveCount(0);
  await tabOf(page, "Settings").click();
  await expect(page.getByRole("main").getByRole("heading", { name: "Settings" })).toBeVisible();
  await expect(page.getByRole("link", { name: "Edit settings" })).toHaveCount(0);
});

test("stop a running compute: the confirm says what happens to queries and results, then :stop", async ({ page }) => {
  const stubs = await open(page, "/w/acme/computes");
  await page.getByRole("button", { name: "Stop etl-m" }).click();
  const dialog = page.getByRole("dialog", { name: "Stop etl-m?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("1 query is running now.");
  await expect(dialog).toContainText("a short time to finish and are then ended. Open results are lost.");
  await expect(dialog).toContainText("It stays stopped until someone presses Start.");
  await dialog.getByRole("button", { name: "Stop" }).click();
  await expect(dialog).toBeHidden();
  await expect
    .poll(() => stubs.sent.some((s) => s.method === "POST" && s.path.endsWith("/computes/etl-m:stop")))
    .toBe(true);
  // The list is read again after the stop.
  await expect
    .poll(
      () =>
        stubs.sent.filter((s) => s.method === "GET" && s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes")
          .length,
    )
    .toBeGreaterThan(1);
});

test("a start that the server refuses says why", async ({ page }) => {
  await open(page, "/w/acme/computes", {
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/bi:start": {
      status: 409,
      json: {
        error: {
          code: "KRISHIV_COMPUTE_STOPPED",
          message: "The install's budget of 32 vCPU is used.",
          support_id: "req_1",
        },
      },
    },
  });
  await page.getByRole("button", { name: "Start bi" }).click();
  await expect(page.getByRole("alert")).toContainText("bi did not start. The install's budget of 32 vCPU is used.");
});

test("a list of two pages shows every compute: the list, the filter and the picker", async ({ page }) => {
  const extra = { ...COMPUTES.items[2]!, id: "cmp-9", name: "late-page" };
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page);
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes?*", async (route) => {
    const q = new URL(route.request().url()).searchParams;
    if (q.get("page_token") === "p2") await route.fulfill({ json: { items: [extra] } });
    else await route.fulfill({ json: { items: COMPUTES.items, next_page_token: "p2" } });
  });
  // This route answers the picker's read too, so the stubs' `settled` never sees it: wait on the page instead.
  await page.goto("/w/acme/computes");
  await expect(page.getByRole("region", { name: "Computes" }).getByRole("link")).toHaveCount(COMPUTES.items.length + 1);
  await page.getByRole("searchbox", { name: "Filter computes by name" }).fill("late");
  await expect(page.getByRole("region", { name: "Computes" }).getByRole("link")).toHaveText(["late-page"]);
  await page.goto("/w/acme/sql");
  await page.getByRole("button", { name: /Change compute$/ }).click();
  await expect(page.getByRole("menuitemradio", { name: /^late-page/ })).toBeVisible();
});

/** Answers `tab`'s list on etl-m page by page: `pages` maps the token sent ("" for none) to the answers in turn. */

test("with one compute the page says what a second one is for, to those who may add it", async ({ page }) => {
  const line = page.getByText("Use a second compute to keep jobs away from people's queries.");
  const one = {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes": { json: { items: COMPUTES.items.slice(0, 1) } },
  };
  const maker = {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_CREATE_COMPUTE },
  };
  await open(page, "/w/acme/computes", { ...one, ...maker });
  await expect(line).toBeVisible();
  await expect(page.getByRole("link", { name: "New compute" })).toBeVisible();
  await fitsEverywhere(page, page.getByRole("main"));
  await open(page, "/w/acme/computes", one);
  await expect(page.getByRole("link", { name: "etl-m" })).toBeVisible();
  await expect(line).toHaveCount(0);
  await open(page, "/w/acme/computes", maker);
  await expect(page.getByRole("link", { name: "etl-m" })).toBeVisible();
  await expect(line).toHaveCount(0);
});
