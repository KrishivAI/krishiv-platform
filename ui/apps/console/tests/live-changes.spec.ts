// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The "Live changes" tab of a PostgreSQL connection: its server's replication slots and the setup script.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { LIVE_CHANGES_SERVED } from "../src/lib/catalog/served";
import { EXTERNAL, NOW, runningClock, SLOTS, stubApi, type Overrides } from "./stubs";

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const CON = `${W}/connections/con_crm`;
const TAB = "/w/acme/catalog/__connections/con_crm?tab=changes";
const SCRIPT = 'BEGIN;\nCREATE ROLE "krishiv_cdc" LOGIN REPLICATION;\nCOMMIT;';
const refusal = (status: number, code: string, details?: object) => ({
  status,
  json: { error: { code, message: "Not taken.", support_id: `stub-${status}`, ...(details ? { details } : {}) } },
});

async function open(page: Page, overrides: Overrides = SLOTS, path = TAB) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}
const field = (page: Page, name: string) => page.getByRole("textbox", { name, exact: true });
const rows = (page: Page) => page.getByRole("list", { name: "Replication slots" }).getByRole("listitem");

test("the slots of this connection, each with what is wrong with it", async ({ page }) => {
  await open(page);
  await expect(page.getByRole("link", { name: "Live changes" })).toHaveAttribute("aria-current", "page");
  await expect(rows(page)).toHaveCount(3);
  await expect(rows(page).nth(0)).toContainText(
    "12 GiB of log left before the server drops what it needs, about 25 minutes at this pace",
  );
  await expect(rows(page).nth(1)).toContainText("Nobody reads it, 3 GiB of log held back");
  await expect(rows(page).nth(2)).toContainText("Not checked yet");
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
});

test("watching a slot: a wrong name stays here, one in the list is said, a new one is sent", async ({ page }) => {
  const stubs = await open(page, { ...SLOTS, [`POST ${CON}/slots`]: refusal(409, "conflict") });
  await page.getByRole("button", { name: "Watch a slot" }).click();
  await expect(field(page, "Slot name")).toBeFocused();
  await field(page, "Slot name").fill("Billing-Export");
  await page.getByRole("button", { name: "Watch", exact: true }).click();
  await expect(page.getByText("Use 1 to 63 lower-case letters, digits and underscores.")).toBeVisible();
  expect(stubs.sent.some((s) => s.method === "POST")).toBe(false);

  await field(page, "Slot name").fill("billing_export");
  await page.keyboard.press("Enter");
  await expect(page.getByText("This slot is already in the list.")).toBeVisible();
  const made = stubs.sent.find((s) => s.method === "POST" && s.path === `${CON}/slots`);
  expect(made?.request.postDataJSON()).toEqual({ slot_name: "billing_export" });
  expect(made?.request.headers()["idempotency-key"]).toBeTruthy();
  await field(page, "Slot name").fill("billing_export2");
  await expect(page.getByText("This slot is already in the list.")).toBeHidden();
});

test("to stop watching is asked once and says that the slot stays", async ({ page }) => {
  const stubs = await open(page, { ...SLOTS, [`DELETE ${CON}/slots/slt_old`]: { status: 204 } });
  await page.getByRole("button", { name: "More actions: old_reports" }).click();
  await page.getByRole("menuitem", { name: "Stop watching" }).click();
  const dialog = page.getByRole("dialog", { name: "Stop watching old_reports?" });
  await expect(dialog).toContainText("The slot stays on the server");
  await dialog.getByRole("button", { name: "Stop watching" }).click();
  await expect(dialog).toBeHidden();
  expect(stubs.sent.filter((s) => s.method === "DELETE").map((s) => s.path)).toEqual([`${CON}/slots/slt_old`]);
});

test("the setup script: asked for with the names as typed, then shown to copy", async ({ page }) => {
  const stubs = await open(page, {
    ...EXTERNAL,
    [`GET ${W}/cdc/slots`]: { json: { items: [] } },
    [`POST ${CON}:cdc-script`]: { json: { script: SCRIPT } },
  });
  await expect(page.getByText("No slots here.")).toBeVisible();
  await page.getByRole("button", { name: "Write the script" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Write the script" }).click();
  await expect(field(page, "Tables")).toBeFocused();
  await expect(dialog).toContainText("Enter at least one table.");
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);

  await field(page, "Tables").fill("orders\nsales.Lines");
  await dialog.getByRole("button", { name: "Write the script" }).click();
  await expect(dialog).toBeHidden();
  await expect(page.getByRole("region", { name: "SQL for the database's admin" })).toContainText("CREATE ROLE");
  await expect(page.getByText("The admin puts a password in")).toBeVisible();
  expect(stubs.sent.find((s) => s.path === `${CON}:cdc-script`)?.request.postDataJSON()).toEqual({
    role: "krishiv_cdc",
    publication_name: "krishiv",
    tables: [
      { schema: "public", table: "orders" },
      { schema: "sales", table: "Lines" },
    ],
    publication: "provided",
    service: "self_managed",
    new_role: true,
  });
});

test("names go as typed, and a role that is there already gets no word on a password", async ({ page }) => {
  const stubs = await open(page, { ...SLOTS, [`POST ${CON}:cdc-script`]: { json: { script: "BEGIN;\nCOMMIT;" } } });
  await page.getByRole("button", { name: "Write the script" }).click();
  const dialog = page.getByRole("dialog");
  await field(page, "Tables").fill("orders");
  await field(page, "Role that reads the changes").fill("krishiv ");
  await expect(dialog.getByText("This name starts or ends with a space.")).toHaveCount(1);
  await field(page, "Publication name").fill(" changes");
  await expect(dialog.getByText("This name starts or ends with a space.")).toHaveCount(2);
  await dialog.getByRole("checkbox", { name: "The script makes this role" }).uncheck();
  await dialog.getByRole("button", { name: "Write the script" }).click();
  await expect(dialog).toBeHidden();
  await expect(page.getByText("Krishiv does not run or keep this script.")).toBeVisible();
  await expect(page.getByText("The admin puts a password in")).toHaveCount(0);
  const sent: unknown = stubs.sent.find((s) => s.path === `${CON}:cdc-script`)?.request.postDataJSON();
  expect(sent).toMatchObject({ role: "krishiv ", publication_name: " changes", new_role: false });
});

test("a role the server refuses is said on its field until it is changed", async ({ page }) => {
  await open(page, {
    ...SLOTS,
    [`POST ${CON}:cdc-script`]: refusal(400, "invalid_request", [
      { field: "role", problem: "It is not the role that the connection queries with." },
    ]),
  });
  await page.getByRole("button", { name: "Write the script" }).click();
  await field(page, "Tables").fill("orders");
  await field(page, "Role that reads the changes").fill("reader");
  await page.getByRole("dialog").getByRole("button", { name: "Write the script" }).click();
  await expect(field(page, "Role that reads the changes")).toBeFocused();
  await expect(page.getByText("It is not the role that the connection queries with.")).toBeVisible();
  await field(page, "Role that reads the changes").fill("krishiv_cdc");
  await expect(page.getByText("It is not the role that the connection queries with.")).toBeHidden();
});

test("who may only use the connection sees the slots and changes nothing", async ({ page }) => {
  const shown = EXTERNAL[`GET ${CON}`] as { json: object };
  await open(page, {
    ...SLOTS,
    [`GET ${CON}`]: { json: { ...shown.json, options: { host: "db.example.com" }, secret_refs: {} } },
  });
  await expect(rows(page)).toHaveCount(3);
  await expect(page.getByRole("button", { name: "Watch a slot" })).toHaveCount(0);
  await expect(rows(page).getByRole("button")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Write the script" })).toHaveCount(0);
});

test("a list that cannot be read says so and can be read again", async ({ page }) => {
  await open(page, { ...SLOTS, [`GET ${W}/cdc/slots`]: refusal(500, "internal") });
  await expect(page.getByRole("button", { name: "Try again" })).toBeVisible();
  await expect(page.getByText("No slots here.")).toHaveCount(0);
});

test("a later read that fails keeps the slots, says from when they are, and the time goes on", async ({ page }) => {
  await runningClock(page);
  const overrides: Overrides = { ...SLOTS };
  const stubs = await stubApi(page, overrides);
  await page.goto(TAB);
  await stubs.settled();
  await expect(rows(page)).toHaveCount(3);
  await expect(rows(page).nth(0)).not.toContainText("Last checked");
  overrides[`GET ${W}/cdc/slots`] = refusal(400, "invalid_request");
  await page.clock.fastForward(3_600_000);
  await expect(page.getByText(/^The slots could not be read again\. This is the list of /)).toBeVisible();
  await expect(rows(page)).toHaveCount(3);
  await expect(rows(page).nth(0)).toContainText("Last checked");
});

test("a Kafka connection has no such tab", async ({ page }) => {
  const shown = EXTERNAL[`GET ${CON}`] as { json: object };
  const stubs = await open(page, { ...SLOTS, [`GET ${CON}`]: { json: { ...shown.json, kind: "kafka" } } });
  await expect(page.getByRole("link", { name: "Live changes" })).toHaveCount(0);
  await expect(page.getByRole("link", { name: "Overview" })).toHaveAttribute("aria-current", "page");
  expect(stubs.sent.some((s) => s.path.endsWith("/cdc/slots"))).toBe(false);
});

// The rest waits for its routes: until then nothing on the page leads to it.
const OP = {
  id: "op_cdc",
  kind: "connection.cdc_check",
  created_at: NOW,
  target: { kind: "connection", id: "con_crm" },
};
const LATER = "the routes for live changes are not served yet";

test("without the routes there is no check and nothing to do for a slot that Krishiv made", async ({ page }) => {
  test.skip(LIVE_CHANGES_SERVED, "they are served");
  await open(page, { ...SLOTS, [`GET ${W}/cdc/slots`]: { json: { items: [orphan("in_use")] } } });
  await expect(rows(page)).toContainText("something still reads it");
  await expect(rows(page).getByRole("button")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Check the setup" })).toHaveCount(0);
});

const orphan = (orphan_cause: string) => ({
  id: "slt_ours",
  connection_id: "con_crm",
  slot_name: "krishiv_old",
  origin: "managed",
  state: "orphaned",
  orphan_cause,
  pipeline_id: "pl_1",
  checked_at: NOW,
  created_at: NOW,
});

test("the setup check: what to fix first, the SQL for a missing table, then asked again", async ({ page }) => {
  test.skip(!LIVE_CHANGES_SERVED, LATER);
  const finding = (code: string, severity: string, message: string, fix: string | null) => ({
    code,
    severity,
    message,
    fix,
    table: null,
  });
  const overrides: Overrides = {
    ...SLOTS,
    [`POST ${CON}:cdc-check`]: { status: 202, json: { ...OP, state: "running" } },
    [`GET ${W}/operations/op_cdc`]: {
      json: {
        ...OP,
        state: "succeeded",
        progress: {
          passes: false,
          findings: [
            finding("log_kept_during_copy", "note", "The source keeps its log while a table is copied.", null),
            finding("wal_unbounded", "refuse", "max_slot_wal_keep_size is -1.", "Set max_slot_wal_keep_size."),
            finding("not_published", "refuse", "public.orders is not in the publication.", "Add it."),
          ],
          add_tables: 'ALTER PUBLICATION "krishiv" ADD TABLE "public"."orders";',
        },
      },
    },
  };
  const stubs = await open(page, overrides);
  await page.getByRole("button", { name: "Check the setup" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Check", exact: true }).click();
  await expect(dialog).toContainText("Enter at least one table.");
  await expect(dialog.getByRole("checkbox")).toHaveCount(0);
  await field(page, "Tables").fill("orders");
  await dialog.getByRole("button", { name: "Check", exact: true }).click();
  await expect(dialog).toBeHidden();
  const found = page.getByRole("list", { name: "What the check found" }).getByRole("listitem");
  await expect(found).toHaveCount(3);
  await expect(found.nth(0)).toContainText("max_slot_wal_keep_size is -1.");
  await expect(found.nth(2)).toContainText("The source keeps its log");
  await expect(page.getByRole("status").filter({ hasText: "2 things to fix" })).toHaveCount(1);
  await expect(page.getByRole("region", { name: "SQL that adds the missing tables" })).toContainText("ADD TABLE");
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);

  // The answers stay, and a server without a limit for its log can be accepted now.
  await page.getByRole("button", { name: "Check the setup" }).click();
  await expect(field(page, "Tables")).toHaveValue("orders");
  await dialog.getByRole("checkbox", { name: "Go on although the server sets no limit for its log" }).check();
  await dialog.getByRole("button", { name: "Check", exact: true }).click();
  await expect(dialog).toBeHidden();
  const sent = stubs.sent.filter((s) => s.path === `${CON}:cdc-check`).map((s) => s.request.postDataJSON() as object);
  const first = {
    publication_name: "krishiv",
    tables: [{ schema: "public", table: "orders" }],
    publication: "provided",
    service: "self_managed",
  };
  expect(sent).toEqual([first, { ...first, allow_unbounded_wal: true }]);
});

test("a connection without a role for changes is said in the check, with the way to add one", async ({ page }) => {
  test.skip(!LIVE_CHANGES_SERVED, LATER);
  const refused = refusal(409, "conflict");
  Object.assign(refused.json.error, { class: "KRISHIV_CDC_NO_REPLICATION_ROLE" });
  await open(page, { ...SLOTS, [`POST ${CON}:cdc-check`]: refused });
  await page.getByRole("button", { name: "Check the setup" }).click();
  const dialog = page.getByRole("dialog");
  await field(page, "Tables").fill("orders");
  await page.getByRole("dialog").getByRole("button", { name: "Check", exact: true }).click();
  await expect(dialog.getByRole("link", { name: "Edit the connection" })).toHaveAttribute("href", /con_crm\/edit$/);
});

test("a slot that Krishiv lost is dropped by its name, and a refusal of the source is said", async ({ page }) => {
  test.skip(!LIVE_CHANGES_SERVED, LATER);
  const failed = { code: "not_ready", message: "The slot is being read.", support_id: "s-1" };
  const overrides: Overrides = {
    ...SLOTS,
    [`GET ${W}/cdc/slots`]: { json: { items: [orphan("in_use")] } },
    [`POST ${W}/cdc/slots/slt_ours:drop`]: { status: 202, json: { ...OP, state: "pending" } },
    [`GET ${W}/operations/op_cdc`]: { json: { ...OP, state: "failed", error: failed } },
  };
  const stubs = await open(page, overrides);
  await page.getByRole("button", { name: "More actions: krishiv_old" }).click();
  await expect(page.getByRole("menuitem", { name: "Open its pipeline" })).toHaveAttribute("href", /pipelines\/pl_1$/);
  await page.getByRole("menuitem", { name: "Drop the slot" }).click();
  const dialog = page.getByRole("dialog", { name: "Drop krishiv_old?" });
  const drop = dialog.getByRole("button", { name: "Drop the slot" });
  await expect(drop).toBeDisabled();
  await dialog.getByRole("textbox").fill("krishiv_old");
  await drop.click();
  await expect(dialog).toContainText("The slot is being read.");
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
  overrides[`GET ${W}/operations/op_cdc`] = { json: { ...OP, state: "succeeded" } };
  await drop.click();
  await expect(dialog).toBeHidden();
  const sent = stubs.sent.find((s) => s.path.endsWith(":drop"));
  expect(sent?.request.postDataJSON()).toEqual({ slot_name: "krishiv_old" });
});

test("a slot that is not ours is only marked as handled", async ({ page }) => {
  test.skip(!LIVE_CHANGES_SERVED, LATER);
  const stubs = await open(page, {
    ...SLOTS,
    [`GET ${W}/cdc/slots`]: { json: { items: [orphan("not_ours")] } },
    [`POST ${W}/cdc/slots/slt_ours:mark-handled`]: { status: 204 },
  });
  await page.getByRole("button", { name: "More actions: krishiv_old" }).click();
  await expect(page.getByRole("menuitem", { name: "Drop the slot" })).toHaveCount(0);
  await page.getByRole("menuitem", { name: "Mark as handled" }).click();
  const dialog = page.getByRole("dialog", { name: "Mark krishiv_old as handled?" });
  await expect(dialog).toContainText("changes nothing on the database");
  await dialog.getByRole("textbox").fill("krishiv_old");
  await dialog.getByRole("button", { name: "Mark as handled" }).click();
  await expect(dialog).toBeHidden();
  const sent = stubs.sent.find((s) => s.path.endsWith(":mark-handled"));
  expect(sent?.request.postDataJSON()).toEqual({ slot_name: "krishiv_old" });
});
