// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Add data's rows for databases and Kafka, and the step that lists the connections of a kind.
import AxeBuilder from "@axe-core/playwright";
import { expect, test } from "@playwright/test";
import { FOREIGN_CATALOGS_SERVED } from "../src/lib/catalog/served";
import { CAPABILITIES, NOW, stubApi } from "./stubs";

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const START = "/w/acme/catalog/__new-table";
const connection = (id: string, name: string, kind: string, options: object) => ({
  id,
  name,
  kind,
  options,
  secret_refs: { password: "main.app.pw" },
  owner: "usr_asha",
  created_at: NOW,
  version: 1,
});
const CRM_PG = connection("con_crm", "crm_pg", "postgres", { host: "db.example.com", port: 5432, database: "app" });
const EVENTS = connection("con_events", "events", "kafka", { bootstrap_servers: "k1.example.com:9092" });
const CREATOR = {
  [`GET ${W}/me/capabilities`]: { json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, connection: ["CREATE"] } } },
};
const has = (...items: object[]) => ({ [`GET ${W}/connections`]: { json: { items } } });

test("a source that nothing can read yet says so and leads nowhere", async ({ page }) => {
  const stubs = await stubApi(page, CREATOR);
  await page.goto(`${START}?from=kafka`);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Add data");
  const rows = page.getByRole("main").getByRole("listitem");
  for (const name of FOREIGN_CATALOGS_SERVED
    ? ["Kafka", "Files in Amazon S3"]
    : ["Postgres", "Kafka", "Files in Amazon S3"]) {
    await expect(rows.filter({ hasText: name })).toContainText("Not in this release");
    await expect(rows.filter({ hasText: name }).getByRole("link")).toHaveCount(0);
  }
  await stubs.idle();
  expect(stubs.sent.filter((s) => s.path === `${W}/connections`)).toEqual([]);
});

test.describe("from a database", () => {
  test.skip(!FOREIGN_CATALOGS_SERVED, "a database cannot be registered yet");

  test("the connections of its kind are listed, and a new one starts with the kind chosen", async ({ page }) => {
    await stubApi(page, { ...CREATOR, ...has(CRM_PG, EVENTS) });
    await page.goto(START);
    await page.getByRole("main").getByRole("link", { name: "Postgres" }).press("Enter");
    await expect(page).toHaveURL(/__new-table\?from=postgres$/);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Read from Postgres");
    const list = page.getByRole("list", { name: "Connections" });
    await expect(list.getByRole("listitem")).toHaveText([/crm_pg\s*db\.example\.com:5432/]);
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
    await expect(page.getByRole("link", { name: "New connection" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/__connect?kind=postgres",
    );
    await page.goBack();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Add data");
    await page.goForward();
    await list.getByRole("link", { name: "crm_pg" }).click();
    await expect(page).toHaveURL(/__connections\/con_crm$/);
  });

  test("with none, it says what a connection is, or who can make one", async ({ page }) => {
    await stubApi(page, { ...CREATOR, ...has(EVENTS) });
    await page.goto(`${START}?from=postgres`);
    await expect(page.getByRole("heading", { name: "No Postgres connection yet" })).toBeVisible();
    await expect(page.getByRole("link", { name: "New connection" })).toBeVisible();
    await page.unrouteAll();
    await stubApi(page, has());
    await page.reload();
    await expect(page.getByText("Ask the person who runs Krishiv to make one.")).toBeVisible();
    await expect(page.getByRole("link", { name: "New connection" })).toHaveCount(0);
  });

  test("a list that cannot be read says so, and is not taken for an empty one", async ({ page }) => {
    await stubApi(page, {
      ...CREATOR,
      [`GET ${W}/connections`]: {
        status: 403,
        json: { error: { code: "permission_denied", message: "No.", support_id: "s1" } },
      },
    });
    await page.goto(`${START}?from=postgres`);
    await expect(page.getByText("No Postgres connection yet")).toHaveCount(0);
    await expect(page.locator(".k-error, [role=alert]").first()).toBeVisible();
  });
});
