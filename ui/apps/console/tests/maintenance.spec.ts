// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The cleanup settings on a table's Health tab and in the workspace settings: where each value comes from, a save
// that sends the whole level on its version, the bounds, the question before orphan files are deleted, a `412`, and
// what a reader, a refusal, a table Krishiv does not clean and a failed read show.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import {
  TABLE_MAINTENANCE,
  TABLE_MAINTENANCE_PATH,
  WORKSPACE_MAINTENANCE,
  WORKSPACE_MAINTENANCE_PATH,
} from "./maintenance-stubs";
import { lookedUp, NOW, stubApi, type Overrides } from "./stubs";
import { TABLE_HEALTH } from "./table-health";
import { fitsEverywhere } from "./widths";

const GET_TABLE = `GET ${TABLE_MAINTENANCE_PATH}`;
const PUT_TABLE = `PUT ${TABLE_MAINTENANCE_PATH}`;
const PUT_WORKSPACE = `PUT ${WORKSPACE_MAINTENANCE_PATH}`;

async function open(page: Page, path: string, overrides: Overrides) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}
const table = (over: Overrides = {}): Overrides => ({
  ...lookedUp("tbl_order", "table", "main.sales.order"),
  ...TABLE_HEALTH,
  ...over,
});
const openTable = (page: Page, overrides = table()) =>
  open(page, "/w/acme/catalog/main/sales/order?tab=health", overrides);
const panel = (page: Page) => page.getByRole("region", { name: "Automatic cleanup" });
const expiry = (page: Page) => panel(page).getByRole("combobox", { name: "Remove old snapshots" });
const orphans = (page: Page) => panel(page).getByRole("combobox", { name: "Delete orphan files" });
const keepDays = (page: Page) => panel(page).getByRole("textbox", { name: "Days to keep a snapshot" });
const keepLast = (page: Page) => panel(page).getByRole("textbox", { name: "Newest snapshots to keep" });
const olderThan = (page: Page) => panel(page).getByRole("textbox", { name: "Days before an orphan file" });
const save = (page: Page) => panel(page).getByRole("button", { name: "Save cleanup settings" });
const puts = (stubs: Awaited<ReturnType<typeof open>>) => stubs.sent.filter((s) => s.method === "PUT");
const NOTHING_SET = {
  snapshot_expiry: { enabled: null, keep_days: null, keep_last: null },
  orphans: { enabled: null, older_than_days: null },
};

test("a table's settings say what applies, where it is set, and the bounds", async ({ page }) => {
  await openTable(page);
  await expect(expiry(page)).toHaveValue("");
  await expect(expiry(page).locator("option").first()).toHaveText("As the workspace: On");
  await expect(keepDays(page)).toHaveValue("");
  await expect(keepDays(page)).toHaveAccessibleDescription(
    /Now: 30 \(set on the workspace\)\.\s+From 1 to 3,650\. Leave empty for 30, the inherited value\./,
  );
  await expect(keepLast(page)).toHaveValue("5");
  await expect(keepLast(page)).toHaveAccessibleDescription(/Now: 5 \(set on this table\)\./);
  await expect(orphans(page)).toHaveAccessibleDescription(/Now: Off \(the default\)\./);
  await expect(olderThan(page)).toHaveAccessibleDescription(/From 7 to 3,650\./);
  await expect(panel(page)).toContainText("no cleanup runs yet");
  await expect(save(page)).toBeDisabled();
});

test("a save with the keyboard sends the whole level on its version, and an emptied field inherits", async ({
  page,
}) => {
  const saved = {
    ...TABLE_MAINTENANCE,
    version: 5,
    snapshot_expiry: {
      ...TABLE_MAINTENANCE.snapshot_expiry,
      keep_days: { ...TABLE_MAINTENANCE.snapshot_expiry.keep_days, value: 60, source: "table" },
      keep_last: { ...TABLE_MAINTENANCE.snapshot_expiry.keep_last, value: 1, source: "default" },
    },
  };
  const stubs = await openTable(page, table({ [PUT_TABLE]: { json: saved } }));
  await keepDays(page).focus();
  await page.keyboard.type("60");
  await page.keyboard.press("Tab");
  await expect(keepLast(page)).toBeFocused();
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.press("Delete");
  await page.keyboard.press("Enter");
  await expect(panel(page).getByRole("status")).toHaveText("Cleanup settings saved.");
  await expect(panel(page).getByRole("status")).toBeFocused();
  const [put] = puts(stubs);
  expect(put?.request.postDataJSON()).toEqual({
    ...NOTHING_SET,
    snapshot_expiry: { ...NOTHING_SET.snapshot_expiry, keep_days: 60 },
  });
  expect(await put?.request.headerValue("If-Match")).toBe('"4"');
  await expect(keepDays(page)).toHaveValue("60");
  await expect(keepLast(page)).toHaveValue("");
  await expect(save(page)).toBeDisabled();
});

test("a number out of its bounds is said at its field, and nothing is sent", async ({ page }) => {
  const stubs = await openTable(page);
  await olderThan(page).fill("6");
  await save(page).click();
  await expect(olderThan(page)).toBeFocused();
  await expect(olderThan(page)).toHaveAccessibleDescription(
    /Enter a whole number from 7 to 3,650, or leave it empty\./,
  );
  expect(puts(stubs)).toHaveLength(0);
  await fitsEverywhere(page, panel(page));
  await panel(page).getByRole("button", { name: "Undo edits" }).click();
  await expect(olderThan(page)).toHaveValue("");
  await expect(olderThan(page)).not.toHaveAttribute("aria-invalid");
});

test("turning on the deletion of orphan files asks first; Cancel sends nothing", async ({ page }) => {
  const on = {
    ...TABLE_MAINTENANCE,
    version: 5,
    orphans: { ...TABLE_MAINTENANCE.orphans, enabled: { value: true, source: "table", inherited: false } },
  };
  const stubs = await openTable(page, table({ [PUT_TABLE]: { json: on } }));
  await orphans(page).selectOption("on");
  await save(page).click();
  const dialog = page.getByRole("dialog", { name: "Turn on the deletion of orphan files?" });
  await expect(dialog).toContainText("Deleted files cannot be brought back.");
  await fitsEverywhere(page, dialog, { modal: true });
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(dialog).toBeHidden();
  expect(puts(stubs)).toHaveLength(0);
  await expect(orphans(page)).toHaveValue("on");
  await save(page).click();
  await dialog.getByRole("button", { name: "Turn on and save" }).click();
  await expect(panel(page).getByRole("status")).toBeVisible();
  await expect(dialog).toBeHidden();
  expect(puts(stubs).map((s) => (s.request.postDataJSON() as typeof NOTHING_SET).orphans.enabled)).toEqual([true]);
});

test("settings someone else changed are read again, and what was typed is kept", async ({ page }) => {
  const overrides = table({ [PUT_TABLE]: { status: 412, json: ERROR("conflict") } });
  const stubs = await openTable(page, overrides);
  await keepDays(page).fill("60");
  overrides[GET_TABLE] = {
    json: {
      ...TABLE_MAINTENANCE,
      version: 9,
      orphans: {
        ...TABLE_MAINTENANCE.orphans,
        older_than_days: { ...TABLE_MAINTENANCE.orphans.older_than_days, value: 21, source: "table" },
      },
    },
  };
  await save(page).click();
  await expect(panel(page).getByRole("alert")).toContainText("Someone else changed these settings.");
  await expect(keepDays(page)).toHaveValue("60");
  await expect(olderThan(page)).toHaveValue("21");
  overrides[PUT_TABLE] = { json: { ...TABLE_MAINTENANCE, version: 10 } };
  await save(page).click();
  await expect(panel(page).getByRole("status")).toBeVisible();
  const sent = puts(stubs);
  expect(await Promise.all(sent.map((s) => s.request.headerValue("If-Match")))).toEqual(['"4"', '"9"']);
  expect((sent[1]?.request.postDataJSON() as typeof NOTHING_SET).orphans.older_than_days).toBe(21);
});

test("a field put back to its value does not undo what someone else sets later", async ({ page }) => {
  const overrides = table({ [PUT_TABLE]: { status: 412, json: ERROR("conflict") } });
  const stubs = await openTable(page, overrides);
  await keepLast(page).fill("8");
  await expect(save(page)).toBeEnabled();
  await keepLast(page).fill("5");
  await expect(save(page)).toBeDisabled();
  await keepDays(page).fill("60");
  const { snapshot_expiry } = TABLE_MAINTENANCE;
  overrides[GET_TABLE] = {
    json: {
      ...TABLE_MAINTENANCE,
      version: 9,
      snapshot_expiry: { ...snapshot_expiry, keep_last: { ...snapshot_expiry.keep_last, value: 20 } },
    },
  };
  await save(page).click();
  await expect(panel(page).getByRole("alert")).toContainText("Someone else changed these settings.");
  await expect(keepLast(page)).toHaveValue("20");
  overrides[PUT_TABLE] = { json: { ...TABLE_MAINTENANCE, version: 10 } };
  await save(page).click();
  await expect(panel(page).getByRole("status")).toBeVisible();
  const sent = puts(stubs)[1]?.request.postDataJSON() as { snapshot_expiry: unknown };
  expect(sent.snapshot_expiry).toEqual({ enabled: null, keep_days: 60, keep_last: 20 });
});

test("when the changed settings cannot be read, it says so and keeps what was typed", async ({ page }) => {
  const overrides = table({ [PUT_TABLE]: { status: 412, json: ERROR("conflict") } });
  await openTable(page, overrides);
  await keepDays(page).fill("60");
  overrides[GET_TABLE] = { status: 400, json: ERROR("invalid") };
  await save(page).click();
  await expect(panel(page).getByRole("alert")).toContainText("the new values could not be read");
  await expect(keepDays(page)).toHaveValue("60");
});

test("a refused save says the server's reason and keeps what was typed", async ({ page }) => {
  await openTable(page, table({ [PUT_TABLE]: { status: 400, json: ERROR("invalid") } }));
  await keepDays(page).fill("60");
  await save(page).click();
  await expect(panel(page).getByRole("alert")).toContainText("The settings were not saved: refused");
  await expect(keepDays(page)).toHaveValue("60");
  await expect(save(page)).toBeEnabled();
});

test("whoever may not change the settings reads them, without a form", async ({ page }) => {
  await openTable(page, table({ [GET_TABLE]: { json: { ...TABLE_MAINTENANCE, can_change: false } } }));
  await expect(panel(page)).toContainText("Now: 5 (set on this table).");
  await expect(panel(page).getByRole("textbox")).toHaveCount(0);
  await expect(panel(page).getByRole("combobox")).toHaveCount(0);
  await expect(panel(page).getByRole("button")).toHaveCount(0);
  await fitsEverywhere(page, panel(page));
});

for (const status of [403, 404])
  test(`settings that are refused with ${status} are left out, and the health stays`, async ({ page }) => {
    await openTable(page, table({ [GET_TABLE]: { status, json: ERROR("no") } }));
    await expect(page.getByRole("region", { name: "Table health" })).toContainText("72 of 100");
    await expect(panel(page)).toHaveCount(0);
  });

test("a table Krishiv does not clean says so in one line", async ({ page }) => {
  const json = { ...TABLE_MAINTENANCE, applies: false, can_change: false };
  await openTable(page, table({ [GET_TABLE]: { json } }));
  await expect(panel(page)).toContainText("Krishiv does not clean this table");
  await expect(panel(page)).not.toContainText("Now:");
});

test("settings that cannot be read say so with Retry in their panel only", async ({ page }) => {
  const overrides = table({ [GET_TABLE]: { status: 500, json: ERROR("broken") } });
  await openTable(page, overrides);
  await expect(page.getByRole("region", { name: "Table health" })).toContainText("72 of 100");
  const retry = page.getByRole("button", { name: "Try again" });
  await expect(retry).toHaveCount(1);
  overrides[GET_TABLE] = { json: TABLE_MAINTENANCE };
  await panel(page).getByRole("button", { name: "Try again" }).click();
  await expect(keepLast(page)).toHaveValue("5");
});

test("the workspace's settings have the same form, against the defaults", async ({ page }) => {
  const json = { ...WORKSPACE_MAINTENANCE, version: 2 };
  const stubs = await open(page, "/w/acme/settings/general", { [PUT_WORKSPACE]: { json } });
  await expect(expiry(page).locator("option").first()).toHaveText("Default: On");
  await expect(keepDays(page)).toHaveValue("30");
  await fitsEverywhere(page, panel(page));
  await orphans(page).selectOption("on");
  await save(page).click();
  const dialog = page.getByRole("dialog", { name: "Turn on the deletion of orphan files?" });
  await expect(dialog).toContainText("every table that inherits this setting");
  await dialog.getByRole("button", { name: "Turn on and save" }).click();
  await expect(panel(page).getByRole("status")).toBeVisible();
  const [put] = puts(stubs);
  expect(put?.path).toBe(WORKSPACE_MAINTENANCE_PATH);
  expect(await put?.request.headerValue("If-Match")).toBe('"1"');
  expect(put?.request.postDataJSON()).toEqual({
    snapshot_expiry: { ...NOTHING_SET.snapshot_expiry, keep_days: 30 },
    orphans: { enabled: true, older_than_days: null },
  });
});
