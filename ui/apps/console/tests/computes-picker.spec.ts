// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The compute picker of the SQL page; the notebook has the same one.
import { expect, test } from "@playwright/test";
import { COMPUTES, NOW, SETTINGS, SIZES, stubApi } from "./stubs";
import { open } from "./computes-page";

test("the compute picker: default first, the choice kept per workspace, a link to the list", async ({ page }) => {
  const stubs = await open(page, "/w/acme/sql");
  const picker = page.getByRole("button", { name: /Change compute$/ });
  await expect(picker).toHaveAccessibleName("Compute: default, XS, Running. Change compute");
  expect(stubs.sent.some((s) => new URL(s.request.url()).searchParams.get("usable") === "1")).toBe(true);
  await picker.click();
  const menu = page.getByRole("menu", { name: /Change compute$/ });
  await expect(menu.getByRole("menuitemradio")).toHaveText([/^etl-m/, /^default/, /^bi/]);
  await expect(menu.getByRole("menuitemradio", { checked: true })).toHaveText(/^default/);
  // Open edition: no price an hour.
  await expect(menu).not.toContainText("an hour");
  await menu.getByRole("menuitemradio", { name: /^etl-m/ }).click();
  await expect(picker).toHaveAccessibleName("Compute: etl-m, M, Running. Change compute");
  await expect(picker).toBeFocused();
  await page.reload();
  await expect(page.getByRole("button", { name: /Change compute$/ })).toHaveAccessibleName(
    "Compute: etl-m, M, Running. Change compute",
  );
  await page.getByRole("button", { name: /Change compute$/ }).click();
  await page.getByRole("menuitem", { name: "Manage computes" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/computes$/);
});

test("a choice saved in another tab shows in this one without a reload", async ({ context, page }) => {
  await open(page, "/w/acme/sql");
  const picker = page.getByRole("button", { name: /Change compute$/ });
  await expect(picker).toHaveAccessibleName("Compute: default, XS, Running. Change compute");
  const other = await context.newPage();
  await stubApi(other);
  await other.goto("/w/acme/sql");
  await other.getByRole("button", { name: /Change compute$/ }).click();
  await other.getByRole("menuitemradio", { name: /^bi/ }).click();
  await expect(picker).toHaveAccessibleName(/^Compute: bi, .*Change compute$/);
});

const DEFAULT_SETTING = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/settings/compute.default";

test("the picker starts on the workspace's default compute until the person chooses one", async ({ page }) => {
  await open(page, "/w/acme/sql", { [DEFAULT_SETTING]: { json: { ...SETTINGS["compute.default"], value: "cmp-1" } } });
  const picker = page.getByRole("button", { name: /Change compute$/ });
  await expect(picker).toHaveAccessibleName("Compute: etl-m, M, Running. Change compute");
  await picker.click();
  await page.getByRole("menuitemradio", { name: /^bi/ }).click();
  await page.reload();
  await expect(page.getByRole("button", { name: /Change compute$/ })).toHaveAccessibleName(
    /^Compute: bi, .*Change compute$/,
  );
});

test("the picker shows no compute while the workspace's default is loading, then starts on it", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page);
  let answer: () => void = () => {};
  const held = new Promise<void>((resolve) => (answer = resolve));
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/settings/compute.default", async (route) => {
    await held;
    await route.fulfill({ json: { ...SETTINGS["compute.default"], value: "cmp-1" } });
  });
  const usable = page.waitForResponse((r) => /\/api\/v1\/w\/[^/]+\/computes(\?|$)/.test(r.url()));
  await page.goto("/w/acme/sql");
  await usable;
  // `default` is usable and running: without the wait the picker would take it, and a run could start there.
  await expect(page.getByRole("button", { name: /Change compute$/ })).toHaveCount(0);
  answer();
  await expect(page.getByRole("button", { name: /Change compute$/ })).toHaveAccessibleName(
    "Compute: etl-m, M, Running. Change compute",
  );
});

for (const [what, answer] of [
  ["names a compute that is gone", { json: { ...SETTINGS["compute.default"], value: "cmp-gone" } }],
  ["is not set", { json: { ...SETTINGS["compute.default"], value: null } }],
  ["does not load", { status: 503, json: { error: "unavailable" } }],
] as const) {
  test(`a workspace default that ${what} leaves the picker on the compute named default`, async ({ page }) => {
    await open(page, "/w/acme/sql", { [DEFAULT_SETTING]: answer });
    await expect(page.getByRole("button", { name: /Change compute$/ })).toHaveAccessibleName(
      "Compute: default, XS, Running. Change compute",
    );
  });
}

test("the picker shows the price an hour on cloud sizes and is absent without a usable compute", async ({ page }) => {
  const cloud = { items: SIZES.items.map((s) => ({ ...s, credits_per_hour: s.name === "M" ? 4 : 1 })) };
  await open(page, "/w/acme/sql", { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/compute-sizes": { json: cloud } });
  await page.getByRole("button", { name: /Change compute$/ }).click();
  await expect(page.getByRole("menuitemradio", { name: /^etl-m/ })).toContainText("4 credits an hour");
  await open(page, "/w/acme/sql", { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes": { json: { items: [] } } });
  await expect(page.getByRole("button", { name: /Change compute$/ })).toHaveCount(0);
});

for (const [state, name, shown] of [
  ["running", "Compute: etl-m, M, Running", "etl-m"],
  ["stopped", "Compute: etl-m, M, Stopped", "etl-m Stopped"],
] as const) {
  test(`one usable compute is used without a question, and says that it is ${state}`, async ({ page }) => {
    const only = COMPUTES.items.filter((c) => c.name === "etl-m").map((c) => ({ ...c, state }));
    await open(page, "/w/acme/sql", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes": { json: { items: only } },
    });
    const link = page.getByRole("link", { name, exact: true });
    await expect(link).toHaveText(shown);
    await expect(link).toHaveAttribute("href", "/w/acme/computes/etl-m");
    await expect(page.getByRole("button", { name: /Change compute$/ })).toHaveCount(0);
  });
}
