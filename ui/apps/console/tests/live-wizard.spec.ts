// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Copy live changes: tables of a PostgreSQL database, or a topic of a Kafka cluster, into a pipeline's files.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { LIVE_CHANGES_SERVED } from "../src/lib/catalog/served";
import { CAPABILITIES, EXTERNAL, NOW, SLOTS, stubApi, type Overrides } from "./stubs";
import { ORDERS } from "./stubs-pipelines";

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const CON = `${W}/connections/con_crm`;
const WIZARD = "/w/acme/catalog/__live?connection=con_crm";
const LATER = "the routes for live changes are not served yet";

const shown = (EXTERNAL[`GET ${CON}`] as { json: object }).json;
const OP = {
  id: "op_cdc",
  kind: "connection.cdc_check",
  created_at: NOW,
  target: { kind: "connection", id: "con_crm" },
};
const mayMake: Overrides = {
  [`GET ${W}/me/capabilities`]: {
    json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, pipeline: ["CREATE"] } },
  },
  [`POST ${W}/pipelines`]: { status: 201, json: { ...ORDERS, id: "pl_live", name: "crm_pg live" } },
};
const checkEnds = (passes: boolean): Overrides => ({
  [`POST ${CON}:cdc-check`]: { status: 202, json: { ...OP, state: "running" } },
  [`GET ${W}/operations/op_cdc`]: {
    json: { ...OP, state: "succeeded", progress: { passes, findings: [], add_tables: null } },
  },
});
const POSTGRES: Overrides = { ...SLOTS, ...mayMake, ...checkEnds(true) };
const KAFKA: Overrides = { ...POSTGRES, [`GET ${CON}`]: { json: { ...shown, name: "events", kind: "kafka" } } };

async function open(page: Page, overrides: Overrides, path = WIZARD) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  const made = () =>
    stubs.sent
      .filter((s) => s.method === "POST" && s.path === `${W}/pipelines`)
      .map((s) => s.request.postDataJSON() as { name: string; files: { path: string; content: string }[] });
  return { ...stubs, made };
}
const field = (page: Page, name: string) => page.getByRole("textbox", { name, exact: true });
const choice = (page: Page, name: string) => page.getByRole("combobox", { name, exact: true });
const make = (page: Page) => page.getByRole("button", { name: "Make the pipeline" });
async function toSales(page: Page) {
  await choice(page, "Catalog").selectOption("main");
  await choice(page, "Schema").selectOption("sales");
}

test("without the routes nothing leads to the wizard, and its address has no page", async ({ page }) => {
  test.skip(LIVE_CHANGES_SERVED, "they are served");
  await open(page, POSTGRES, "/w/acme/catalog/__connections/con_crm?tab=changes");
  await expect(page.getByRole("list", { name: "Replication slots" })).toBeVisible();
  await expect(page.getByRole("link", { name: "Choose tables" })).toHaveCount(0);
  await page.goto(WIZARD);
  await expect(make(page)).toHaveCount(0);
  await expect(page.getByRole("heading", { name: "Copy live changes from crm_pg" })).toHaveCount(0);
});

test("tables of a database: what is missing, the check that must pass, then the files", async ({ page }) => {
  test.skip(!LIVE_CHANGES_SERVED, LATER);
  const stubs = await open(page, POSTGRES, "/w/acme/catalog/__connections/con_crm?tab=changes");
  await page.getByRole("link", { name: "Choose tables" }).click();
  await expect(page.getByRole("heading", { name: "Copy live changes from crm_pg" })).toBeVisible();
  await expect(field(page, "Pipeline name")).toHaveValue("crm_pg live");
  await make(page).click();
  await expect(field(page, "Tables")).toBeFocused();
  await expect(page.getByText("Enter at least one table.")).toBeVisible();
  await expect(page.getByText("Choose where the tables go.")).toHaveCount(1);
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);

  await field(page, "Tables").fill("orders\nbilling.orders");
  await toSales(page);
  await make(page).click();
  await expect(page.getByRole("alert")).toContainText("Check the setup first.");
  expect(stubs.made()).toEqual([]);

  await page.getByRole("button", { name: "Check the setup" }).click();
  await expect(page.getByRole("status").filter({ hasText: "The source is ready." })).toHaveCount(1);
  await expect(page.getByText("Check the setup first.")).toHaveCount(0);
  await make(page).click();
  await expect(page).toHaveURL(/\/w\/acme\/pipelines\/pl_live\/edit$/);
  const [sent] = stubs.made();
  expect(sent?.name).toBe("crm_pg live");
  expect(sent?.files.map((f) => f.path)).toEqual(["spark-pipeline.yml", "transformations/tables.sql"]);
  expect(sent?.files[0]?.content).toContain('catalog: "main"\nschema: "sales"');
  expect(sent?.files[1]?.content).toContain("'public.orders'");
  expect(sent?.files[1]?.content).toContain("billing_orders");
});

test("a check that fails, or answers changed after one that passed, makes no pipeline", async ({ page }) => {
  test.skip(!LIVE_CHANGES_SERVED, LATER);
  const overrides = { ...POSTGRES, ...checkEnds(false) };
  const stubs = await open(page, overrides);
  await field(page, "Tables").fill("orders");
  await toSales(page);
  await page.getByRole("button", { name: "Check the setup" }).click();
  await expect(page.getByRole("status").filter({ hasText: "The source is not ready." })).toHaveCount(1);
  await make(page).click();
  await expect(page.getByRole("alert")).toContainText("Check the setup first.");

  Object.assign(overrides, checkEnds(true));
  await page.getByRole("button", { name: "Check the setup" }).click();
  await expect(page.getByRole("status").filter({ hasText: "The source is ready." })).toHaveCount(1);
  await field(page, "Tables").fill("orders\ncustomers");
  await make(page).click();
  await expect(page.getByRole("alert")).toContainText("Check the setup first.");
  expect(stubs.made()).toEqual([]);
});

test("a publication that Krishiv makes is not named, neither in the form nor in the SQL", async ({ page }) => {
  test.skip(!LIVE_CHANGES_SERVED, LATER);
  const stubs = await open(page, POSTGRES);
  await field(page, "Tables").fill("orders");
  await field(page, "Publication name").fill("");
  await page.getByRole("radio", { name: "Krishiv" }).check();
  await expect(field(page, "Publication name")).toHaveCount(0);
  await toSales(page);
  await page.getByRole("button", { name: "Check the setup" }).click();
  await expect(page.getByRole("status").filter({ hasText: "The source is ready." })).toHaveCount(1);
  await make(page).click();
  await expect(page).toHaveURL(/\/pipelines\/pl_live\/edit$/);
  expect(stubs.made()[0]?.files[1]?.content).toContain("read_cdc");
  expect(stubs.made()[0]?.files[1]?.content).not.toContain("publication");
  const asked = stubs.sent.find((s) => s.path === `${CON}:cdc-check`)?.request.postDataJSON() as object;
  expect(asked).toMatchObject({ publication: "managed", publication_name: "krishiv" });
});

test("a log without a limit counts as accepted only while its box is ticked", async ({ page }) => {
  test.skip(!LIVE_CHANGES_SERVED, LATER);
  const unbounded = { code: "wal_unbounded", severity: "refuse", message: "No limit.", fix: null, table: null };
  const ends = (passes: boolean): Overrides => ({
    [`GET ${W}/operations/op_cdc`]: {
      json: { ...OP, state: "succeeded", progress: { passes, findings: passes ? [] : [unbounded], add_tables: null } },
    },
  });
  const overrides = { ...POSTGRES, ...ends(false) };
  const stubs = await open(page, overrides);
  const box = page.getByRole("checkbox", { name: "Go on although the server sets no limit for its log" });
  await field(page, "Tables").fill("orders");
  await toSales(page);
  await page.getByRole("button", { name: "Check the setup" }).click();
  await box.check();
  await expect(page.getByText("The answers have changed since the check.")).toBeVisible();
  Object.assign(overrides, ends(true));
  await page.getByRole("button", { name: "Check the setup" }).click();
  await expect(page.getByRole("status").filter({ hasText: "The source is ready." })).toHaveCount(1);
  await box.uncheck();
  await make(page).click();
  await expect(page.getByRole("alert")).toContainText("Check the setup first.");
  expect(stubs.made()).toEqual([]);
});

test("a topic with changes from Debezium goes into a table of changes, and a taken name is said", async ({ page }) => {
  test.skip(!LIVE_CHANGES_SERVED, LATER);
  const taken = {
    code: "conflict",
    class: "KRISHIV_PIPELINE_NAME_TAKEN",
    message: "The name is taken.",
    support_id: "s-2",
  };
  const overrides: Overrides = { ...KAFKA, [`POST ${W}/pipelines`]: { status: 409, json: { error: taken } } };
  const stubs = await open(page, overrides, "/w/acme/catalog/__connections/con_crm");
  await page.getByRole("link", { name: "Copy a topic" }).click();
  await expect(page.getByRole("heading", { name: "Copy a topic from events" })).toBeVisible();
  await make(page).click();
  await expect(field(page, "Topic")).toBeFocused();
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
  await page.keyboard.type("shop.public.orders");
  await expect(field(page, "Table")).toHaveValue("orders");
  await page.getByRole("radio", { name: "Changes from Debezium" }).check();
  await expect(field(page, "Table")).toHaveValue("orders_changes");
  await toSales(page);
  await make(page).click();
  await expect(field(page, "Pipeline name")).toBeFocused();
  await expect(field(page, "Pipeline name")).toHaveAttribute("aria-invalid", "true");

  overrides[`POST ${W}/pipelines`] = { status: 201, json: { ...ORDERS, id: "pl_live", name: "shop" } };
  await field(page, "Pipeline name").fill("shop");
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/\/pipelines\/pl_live\/edit$/);
  const sent = stubs.made().at(-1);
  expect(sent?.name).toBe("shop");
  expect(sent?.files[1]?.content).toContain("orders_changes");
  expect(sent?.files[1]?.content).toContain("format => 'debezium'");
  expect(stubs.sent.some((s) => s.path.endsWith(":cdc-check"))).toBe(false);
});

test("who may not make pipelines, or not manage the connection, is told so", async ({ page }) => {
  test.skip(!LIVE_CHANGES_SERVED, LATER);
  const overrides: Overrides = { ...SLOTS };
  await open(page, overrides);
  await expect(page.getByText("You cannot make pipelines here")).toBeVisible();
  await expect(make(page)).toHaveCount(0);
  const used = { ...shown, options: { host: "db.example.com" }, secret_refs: {} };
  Object.assign(overrides, mayMake, { [`GET ${CON}`]: { json: used } });
  await page.reload();
  await expect(page.getByText("You cannot change this connection")).toBeVisible();
  await expect(make(page)).toHaveCount(0);
});
