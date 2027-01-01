// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Register an external Postgres and browse it, against stubs of the draft shapes
// (api/openapi.stub.json). Querying it in place waits for the engine's Postgres reader and is not tested here.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { CONNECTION_SESSIONS_SERVED, CONNECTION_TEST_SERVED, FOREIGN_CATALOGS_SERVED } from "../src/lib/catalog/served";
import { CAPABILITIES, CAPABILITIES_CREATE_JOB, CRM, FOREIGN, NOW, searched, stubApi, type Overrides } from "./stubs";
import { POSTGRES_MANIFEST } from "./stubs-connectors";

const DB_NOTHING = "Nothing to show here";
const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const CONNECTION = {
  id: "con_crm",
  name: "crm_pg",
  kind: "postgres",
  options: {
    host: "db.example.com",
    port: 5432,
    database: "app",
    user: "reader",
    "read.max_sessions": 4,
    "read.statement_timeout_seconds": 300,
  },
  secret_refs: { password: "main.app.crm_pw" },
  owner: "usr_asha",
  created_at: NOW,
  version: 1,
};
const FOUND = {
  checked_at: NOW,
  server_version: "16.4",
  can_query: { ok: true },
  can_replicate: {
    ok: false,
    reason: "Logical decoding is off.",
    fix: "Set wal_level to logical and restart the database.",
  },
  can_fresh_read: { ok: false },
  can_sync: { ok: false },
  warnings: ["This user can write to every table."],
  identity_by_address: false,
};
const operation = (state: string, error?: object) => ({
  id: "op_01jde6x3rgf8xsrbaebxn7q34x",
  kind: "connection.test",
  state,
  target: { type: "connection", id: "con_crm" },
  created_at: NOW,
  ...(error ? { error } : {}),
});
const refusal = (status: number, code: string) => ({
  status,
  json: { error: { code, message: code, support_id: `stub-${status}` } },
});
const CREATOR = {
  [`GET ${W}/me/capabilities`]: { json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, connection: ["CREATE"] } } },
};
const ONE = {
  [`GET ${W}/connections`]: { json: { items: [CONNECTION] } },
  [`GET ${W}/connections/con_crm`]: { json: CONNECTION },
};
async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

/** A form's text field by its whole name: "Database" is not "Database user", and not the field's help button. */
const field = (page: Page, name: string) => page.getByRole("textbox", { name, exact: true });

test.describe("register an external Postgres and browse it", () => {
  test("a new connection, its test, the catalog, then the database's schemas", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/__connect", {
      ...CREATOR,
      ...CRM,
      [`GET ${W}/connections`]: { json: { items: [] } },
      [`POST ${W}/connections`]: { status: 201, json: CONNECTION },
      [`GET ${W}/connections/con_crm`]: { json: CONNECTION },
      [`GET ${W}/connections/con_crm/capabilities`]: { json: FOUND },
      [`POST ${W}/connections/con_crm:test`]: { status: 202, json: operation("succeeded") },
      [`POST ${W}/catalogs`]: { status: 201, json: FOREIGN },
    });
    await page.getByRole("link", { name: "Postgres" }).click();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("New Postgres connection");
    await page.getByRole("button", { name: "Create and continue" }).click();
    await expect(field(page, "Connection name")).toBeFocused();
    await expect(page.getByText("Enter the host only, without postgres:// or a port.")).toBeVisible();
    await expect(page.getByText("Enter the database's name.")).toBeVisible();
    await expect(page.getByText("Enter the database user.")).toBeVisible();

    await field(page, "Connection name").fill("crm_pg");
    await field(page, "Host").fill("postgres://reader:pw@db.example.com/app");
    await field(page, "Database").fill("app");
    await field(page, "Database user").fill("reader");
    await field(page, "Secret with the password").fill("main.app.crm_pw");
    await page.getByRole("button", { name: "Create and continue" }).click();
    await expect(field(page, "Host")).toBeFocused();
    expect(
      stubs.sent.some((s) => s.method === "POST"),
      "a pasted address with a password is not sent",
    ).toBe(false);

    await field(page, "Host").fill("db.example.com");
    await page.getByRole("button", { name: "Create and continue" }).click();
    await expect(page).toHaveURL(
      FOREIGN_CATALOGS_SERVED ? /__connect\?connection=con_crm$/ : /__connections\/con_crm$/,
    );
    const made = stubs.sent.find((s) => s.method === "POST" && s.path === `${W}/connections`);
    expect(made?.request.postDataJSON()).toEqual({
      name: "crm_pg",
      kind: "postgres",
      options: { host: "db.example.com", database: "app", user: "reader" },
      secret_refs: { password: "main.app.crm_pw" },
    });
    expect(made?.request.headers()["idempotency-key"]).toBeTruthy();

    // No page leads to the second step until a catalog can name a connection; its address still opens it.
    if (!FOREIGN_CATALOGS_SERVED) await page.goto("/w/acme/catalog/__connect?connection=con_crm");
    if (CONNECTION_TEST_SERVED) {
      await page.getByRole("button", { name: "Test the connection" }).click();
      const answers = page.getByRole("list", { name: "What this connection can do" }).getByRole("listitem");
      await expect(answers).toHaveCount(4);
      await expect(answers.first()).toContainText("Yes");
      await expect(answers.nth(1)).toContainText("Set wal_level to logical and restart the database.");
      await expect(page.getByText("This user can write to every table.")).toBeVisible();
    }

    await expect(field(page, "Database")).toHaveValue("app");
    await field(page, "Catalog name").fill("crm");
    await field(page, "Schemas").fill("public, sales");
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
    await page.getByRole("button", { name: "Register the database" }).click();
    await expect(page).toHaveURL(/\/w\/acme\/catalog\/__database\/crm$/);
    expect(stubs.sent.find((s) => s.method === "POST" && s.path === `${W}/catalogs`)?.request.postDataJSON()).toEqual({
      name: "crm",
      kind: "foreign",
      connection: "con_crm",
      options: { database: "app", schemas: ["public", "sales"] },
    });
    await expect(page.getByRole("table", { name: "Schemas" }).getByRole("link")).toHaveText(["public", "sales"]);
  });

  test("without the test's routes, neither page offers the test or asks for it", async ({ page }) => {
    test.skip(CONNECTION_TEST_SERVED, "the connection's test is served");
    const stubs = await open(page, "/w/acme/catalog/__connections/con_crm", ONE);
    await expect(page.locator(".k-facts").first()).toHaveText(
      /Host\s*db\.example\.com\s*Port\s*5432\s*Database\s*app\s*Database user\s*reader\s*Created/,
    );
    await expect(page.getByText("300 seconds")).toBeVisible();
    await expect(page.getByRole("button", { name: "Test the connection" })).toHaveCount(0);
    await page.goto("/w/acme/catalog/__connect?connection=con_crm");
    await expect(page.getByText("Step 2 of 2: choose the name")).toBeVisible();
    await expect(page.getByRole("button", { name: "Test the connection" })).toHaveCount(0);
    expect(stubs.sent.filter((s) => /\/connections\/con_crm(:test|\/capabilities)$/.test(s.path))).toEqual([]);
  });

  test("without the sessions' route, a connection's page has no sessions and asks for none", async ({ page }) => {
    test.skip(CONNECTION_SESSIONS_SERVED, "the connection's sessions are served");
    const stubs = await open(page, "/w/acme/catalog/__connections/con_crm", ONE);
    await expect(page.getByRole("heading", { level: 2, name: "Read limits" })).toBeVisible();
    await expect(page.getByRole("heading", { level: 2, name: "Who holds sessions" })).toHaveCount(0);
    expect(stubs.sent.filter((s) => s.path.endsWith("/connections/con_crm/sessions"))).toEqual([]);
  });

  test("while no catalog can name a connection, no page leads to registering a database", async ({ page }) => {
    test.skip(FOREIGN_CATALOGS_SERVED, "a database can be registered");
    await open(page, "/w/acme/catalog/__connect?kind=postgres", {
      ...CREATOR,
      ...ONE,
      [`POST ${W}/connections`]: { status: 201, json: CONNECTION },
    });
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("New Postgres connection");
    await expect(page.getByRole("main")).not.toContainText(/Step \d of|Register/);
    await field(page, "Connection name").fill("crm_pg");
    await field(page, "Host").fill("db.example.com");
    await field(page, "Database").fill("app");
    await field(page, "Database user").fill("reader");
    await field(page, "Secret with the password").fill("main.app.crm_pw");
    await page.getByRole("button", { name: "Create and continue" }).click();
    await expect(page).toHaveURL(/\/catalog\/__connections\/con_crm$/);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("crm_pg");
    await expect(page.getByRole("link", { name: "Register a database with it" })).toHaveCount(0);
  });

  for (const [how, hidden] of [
    ["left out", {}],
    [
      "null",
      {
        user: null,
        "read.max_sessions": null,
        "read.statement_timeout_seconds": null,
        "read.max_estimated_rows": null,
        "read.replica_host": null,
      },
    ],
  ] as const)
    test(`a person who may only use a connection sees no user and no limits (${how})`, async ({ page }) => {
      await open(page, "/w/acme/catalog/__connections/con_crm", {
        [`GET ${W}/connections/con_crm`]: {
          json: {
            ...CONNECTION,
            options: { host: "db.example.com", port: 5432, database: "app", ...hidden },
            secret_refs: {},
          },
        },
      });
      await expect(page.locator(".k-facts").first()).toHaveText(
        /Host\s*db\.example\.com\s*Port\s*5432\s*Database\s*app\s*Created\s*\S.*$/,
      );
      await expect(page.getByRole("heading", { name: "Read limits" })).toHaveCount(0);
      await expect(page.getByRole("main")).not.toContainText(/undefined|null|NaN/);
    });

  test("a test that fails says the server's reason and can be run again", async ({ page }) => {
    test.skip(!CONNECTION_TEST_SERVED, "the connection's test is not served yet");
    await open(page, "/w/acme/catalog/__connections/con_crm", {
      ...ONE,
      [`GET ${W}/connections/con_crm/capabilities`]: refusal(404, "not_found"),
      [`GET ${W}/connections/con_crm/sessions`]: refusal(403, "permission_denied"),
      [`POST ${W}/connections/con_crm:test`]: {
        status: 202,
        json: operation("failed", {
          code: "unavailable",
          message: "The database asked for a cleartext password.",
          support_id: "s1",
        }),
      },
    });
    await expect(page.getByText("This connection has not been tested yet.")).toBeVisible();
    await expect(page.getByText("300 seconds")).toBeVisible();
    if (CONNECTION_SESSIONS_SERVED)
      await expect(page.getByText("People who manage this connection see who holds sessions.")).toBeVisible();
    await page.getByRole("button", { name: "Test the connection" }).click();
    await expect(page.getByRole("alert")).toContainText("The database asked for a cleartext password.");
    await expect(page.getByRole("button", { name: "Test the connection" })).toBeEnabled();
  });

  test("a name already in use keeps what was typed", async ({ page }) => {
    await open(page, "/w/acme/catalog/__connect?connection=con_crm", {
      ...ONE,
      [`GET ${W}/connections/con_crm/capabilities`]: { json: FOUND },
      [`POST ${W}/catalogs`]: refusal(409, "conflict"),
    });
    await field(page, "Catalog name").fill("main");
    await page.getByRole("button", { name: "Register the database" }).click();
    await expect(page.getByRole("alert")).toHaveText("This name is already in use. Choose another name.");
    await expect(field(page, "Catalog name")).toHaveValue("main");
  });

  test("registering without a usable name or a database says so and sends nothing", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/__connect?connection=con_crm", {
      ...ONE,
      [`GET ${W}/connections/con_crm/capabilities`]: { json: FOUND },
    });
    await field(page, "Catalog name").fill("__crm");
    await field(page, "Database").fill(" ");
    await page.getByRole("button", { name: "Register the database" }).click();
    await expect(page.getByText("Enter a catalog name that does not start with two underscores.")).toBeVisible();
    await expect(page.getByText("Enter the database's name.")).toBeVisible();
    await expect(field(page, "Catalog name")).toBeFocused();
    await field(page, "Catalog name").fill("crm");
    await expect(page.getByText("Enter a catalog name that does not start with two underscores.")).toHaveCount(0);
    expect(stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith("/catalogs"))).toEqual([]);
  });

  test("the catalog's first page lists the connections with where they lead", async ({ page }) => {
    await open(page, "/w/acme/catalog", { ...ONE, ...CREATOR });
    const list = page.getByRole("table", { name: "Connections" });
    await expect(list).toContainText(CONNECTION.options.host);
    await expect(list).toContainText(CONNECTION.options.database);
    await page.getByRole("button", { name: "More actions: Catalog" }).click();
    await expect(
      page.getByRole("menuitem", { name: FOREIGN_CATALOGS_SERVED ? "Register a database" : "New connection" }),
    ).toHaveAttribute("href", "/w/acme/catalog/__connect");
    await page.keyboard.press("Escape");
    await list.getByRole("link", { name: CONNECTION.name }).click();
    await expect(page).toHaveURL(/__connections\/con_crm$/);
  });

  test("without the right to create one, only existing connections are offered", async ({ page }) => {
    await open(page, "/w/acme/catalog/__connect", ONE);
    await expect(field(page, "Connection name")).toHaveCount(0);
    await expect(page.getByLabel("Connection", { exact: true }).locator("option:checked")).toHaveText(
      "Choose a connection",
    );
    await expect(page.getByRole("button", { name: "Continue" })).toBeDisabled();
    await page.getByLabel("Connection", { exact: true }).selectOption("crm_pg");
    await page.getByRole("button", { name: "Continue" }).click();
    await expect(page).toHaveURL(/(connection=|__connections\/)con_crm$/);
  });

  test("only a database is offered for a catalog, and another kind ends on its own page", async ({ page }) => {
    const KAFKA = { ...CONNECTION, id: "con_events", name: "events", kind: "kafka", options: {} };
    const MANIFEST = {
      ...POSTGRES_MANIFEST,
      kind: "kafka",
      fields: POSTGRES_MANIFEST.fields.filter((f) => f.name === "host"),
      secrets: [],
    };
    await open(page, "/w/acme/catalog/__connect", {
      ...CREATOR,
      [`GET ${W}/connections`]: { json: { items: [KAFKA, CONNECTION] } },
      [`POST ${W}/connections`]: { status: 201, json: KAFKA },
      [`GET ${W}/connections/con_events`]: { json: KAFKA },
      [`GET ${W}/connectors/kafka/manifest`]: { json: MANIFEST },
    });
    if (FOREIGN_CATALOGS_SERVED) {
      await expect(page.getByLabel("Connection", { exact: true }).locator("option")).toHaveText([
        "Choose a connection",
        "crm_pg",
      ]);
    }
    await page.goto("/w/acme/catalog/__connect?kind=kafka");
    await field(page, "Connection name").fill("events");
    await field(page, "Host").fill("broker.example.com");
    await page.getByRole("button", { name: /^Create/ }).click();
    await expect(page).toHaveURL(/__connections\/con_events$/);
  });

  test("with no right and no connection, the page says who can help", async ({ page }) => {
    await open(page, "/w/acme/catalog/__connect", { [`GET ${W}/connections`]: { json: { items: [] } } });
    await expect(page.getByRole("heading", { name: "No connection to use yet" })).toBeVisible();
  });

  test("a new connection starts with its kind, from what the server offers", async ({ page }) => {
    await open(page, "/w/acme/catalog/__connect", CREATOR);
    await expect(page.getByRole("heading", { level: 2, name: "What do you want to connect to?" })).toBeVisible();
    await expect(field(page, "Connection name")).toHaveCount(0);
    const postgres = page.getByRole("main").getByRole("link", { name: "Postgres" });
    await expect(postgres).toContainText("Full load · Append · Merge · Change data capture");
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
    await postgres.press("Enter");
    await expect(page).toHaveURL(/__connect\?kind=postgres$/);
    await expect(field(page, "Port")).toHaveValue("5432");
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
    await page.getByRole("link", { name: "Cancel" }).click();
    await expect(postgres).toBeVisible();
  });

  test("a kind the server does not have, and a server with none, say so", async ({ page }) => {
    await open(page, "/w/acme/catalog/__connect?kind=oracle", {
      ...CREATOR,
      [`GET ${W}/connectors/oracle/manifest`]: refusal(404, "not_found"),
      [`GET ${W}/connectors`]: { json: { items: [] } },
    });
    await expect(page.getByText("This server has no connector of this kind")).toBeVisible();
    await expect(page.getByRole("button", { name: "Create and continue" })).toHaveCount(0);
    await page.goto("/w/acme/catalog/__connect");
    await expect(page.getByText("No connector is available")).toBeVisible();
  });

  test("what the server refuses is said at its field, and only what was changed is sent", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/__connect?kind=postgres", {
      ...CREATOR,
      [`POST ${W}/connections`]: {
        status: 400,
        json: {
          error: {
            code: "invalid_request",
            message: "The request is not valid.",
            support_id: "s1",
            details: [{ field: "secret_refs.password", problem: "This secret does not exist, or you cannot see it." }],
          },
        },
      },
    });
    await field(page, "Connection name").fill("crm_pg");
    await field(page, "Host").fill("db.example.com");
    await field(page, "Database").fill("app");
    await field(page, "Database user").fill("reader");
    await field(page, "Secret with the password").fill("main.app.gone");
    await page.getByText("More options").click();
    await field(page, "Sessions at once").fill("0");
    await page.getByRole("button", { name: "Create and continue" }).click();
    await expect(field(page, "Sessions at once")).toBeFocused();
    await expect(page.getByText("Enter a whole number from 1 to 64.")).toBeVisible();
    await field(page, "Sessions at once").fill("8");
    await page.getByRole("button", { name: "Create and continue" }).click();
    await expect(field(page, "Secret with the password")).toBeFocused();
    await expect(page.getByText("This secret does not exist, or you cannot see it.")).toBeVisible();
    await expect(field(page, "Host")).toHaveValue("db.example.com");
    const posts = stubs.sent.filter((s) => s.method === "POST" && s.path === `${W}/connections`);
    expect(posts.map((s) => s.request.postDataJSON())).toEqual([
      {
        name: "crm_pg",
        kind: "postgres",
        options: { host: "db.example.com", database: "app", user: "reader", "read.max_sessions": 8 },
        secret_refs: { password: "main.app.gone" },
      },
    ]);
  });

  test("an edit sends only what changed, with the version that was read", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/__connections/con_crm", {
      ...ONE,
      [`PATCH ${W}/connections/con_crm`]: {
        json: { ...CONNECTION, options: { ...CONNECTION.options, host: "db2.example.com" }, version: 2 },
      },
    });
    await page.getByRole("link", { name: "Edit" }).click();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Edit crm_pg");
    await expect(field(page, "Host")).toHaveValue("db.example.com");
    await expect(field(page, "Secret with the password")).toHaveCount(0);
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
    await page.getByRole("button", { name: "Save" }).click();
    await expect(page).toHaveURL(/__connections\/con_crm$/);
    const patches = () => stubs.sent.filter((s) => s.method === "PATCH");
    expect(patches(), "nothing changed, so nothing is sent").toHaveLength(0);

    await page.getByRole("link", { name: "Edit" }).click();
    await field(page, "Host").fill("db2.example.com");
    await field(page, "Host").press("Enter");
    await expect(page).toHaveURL(/__connections\/con_crm$/);
    expect(patches().map((s) => s.request.postDataJSON())).toEqual([{ options: { host: "db2.example.com" } }]);
    expect(patches()[0]?.request.headers()["if-match"]).toContain("1");
  });

  test("a change made by someone else meanwhile is added to the form, and named", async ({ page }) => {
    const theirs = {
      ...CONNECTION,
      options: { ...CONNECTION.options, host: "theirs.example.com", database: "crm" },
      version: 2,
    };
    const stubs = await open(page, "/w/acme/catalog/__connections/con_crm/edit", {
      [`GET ${W}/connections/con_crm`]: [{ json: CONNECTION }, { json: theirs }],
      [`PATCH ${W}/connections/con_crm`]: [refusal(412, "precondition_failed"), { json: { ...theirs, version: 3 } }],
    });
    await field(page, "Host").fill("mine.example.com");
    await page.getByRole("button", { name: "Save" }).click();
    const said = page.getByRole("main").getByRole("alert");
    await expect(said).toContainText("Someone else changed the same fields: Host");
    await expect(said).toContainText("Their changes were added to the form: Database");
    await expect(field(page, "Host")).toHaveValue("mine.example.com");
    await expect(field(page, "Database")).toHaveValue("crm");
    await page.getByRole("button", { name: "Save" }).click();
    await expect(page).toHaveURL(/__connections\/con_crm$/);
    const last = stubs.sent.filter((s) => s.method === "PATCH").at(-1);
    expect(last?.request.postDataJSON()).toEqual({ options: { host: "mine.example.com" } });
    expect(last?.request.headers()["if-match"]).toContain("2");
  });

  test("the form of another connection starts from that connection", async ({ page }) => {
    const other = {
      ...CONNECTION,
      id: "con_erp",
      name: "erp_pg",
      options: { ...CONNECTION.options, host: "erp.example.com" },
    };
    const stubs = await open(page, "/w/acme/catalog/__connections/con_crm/edit", {
      ...ONE,
      [`GET ${W}/connections/con_erp`]: { json: other },
      [`PATCH ${W}/connections/con_erp`]: { json: { ...other, version: 2 } },
    });
    await field(page, "Host").fill("typed.example.com");
    // A link inside the app keeps the page's component, as going back and forward between two forms does.
    await page.evaluate(() => {
      const link = document.createElement("a");
      link.href = "/w/acme/catalog/__connections/con_erp/edit";
      document.body.append(link);
      link.click();
      link.remove();
    });
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Edit erp_pg");
    await expect(field(page, "Host")).toHaveValue("erp.example.com");
    await field(page, "Database").fill("erp");
    await page.getByRole("button", { name: "Save" }).click();
    await expect(page).toHaveURL(/__connections\/con_erp$/);
    const patches = stubs.sent.filter((s) => s.method === "PATCH");
    expect(patches.map((s) => [s.path, s.request.postDataJSON()])).toEqual([
      [`${W}/connections/con_erp`, { options: { database: "erp" } }],
    ]);
  });

  test("a secret is replaced by its name, and its value is never asked for", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/__connections/con_crm", {
      ...ONE,
      [`PATCH ${W}/connections/con_crm`]: {
        json: { ...CONNECTION, secret_refs: { password: "main.app.crm_pw2" }, version: 2 },
      },
    });
    const secrets = page.getByRole("region", { name: "Secrets" });
    await expect(secrets.getByRole("listitem").first()).toContainText("Set, in main.app.crm_pw");
    await expect(secrets.getByRole("listitem").nth(1)).toContainText("Not set");
    await secrets.getByRole("button", { name: "Replace: Secret with the password" }).click();
    const dialog = page.getByRole("dialog", { name: "Replace the secret" });
    await dialog.getByRole("button", { name: "Replace" }).click();
    await expect(dialog.getByText("Enter the secret's name.")).toBeVisible();
    await expect(field(page, "Secret with the password")).toBeFocused();
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
    await field(page, "Secret with the password").fill("main.app.crm_pw2");
    await dialog.getByRole("button", { name: "Replace" }).click();
    await expect(dialog).toHaveCount(0);
    await expect(secrets.getByRole("listitem").first()).toContainText("main.app.crm_pw2");
    const patches = stubs.sent.filter((s) => s.method === "PATCH");
    expect(patches.map((s) => s.request.postDataJSON())).toEqual([{ secret_refs: { password: "main.app.crm_pw2" } }]);
  });

  test("a connection that a catalog reads through is not dropped; another one is", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/__connections/con_crm", {
      ...ONE,
      [`DELETE ${W}/connections/con_crm`]: [
        {
          status: 409,
          json: {
            error: {
              code: "conflict",
              class: "KRISHIV_FOREIGN_CATALOG_IN_USE",
              message: "A foreign catalog reads through this connection. Delete the catalog first.",
              support_id: "s1",
              details: { catalogs: ["crm"], others: false },
            },
          },
        },
        { status: 204 },
      ],
    });
    await page
      .getByRole("main")
      .getByRole("button", { name: /crm_pg/ })
      .click();
    await page.getByRole("menuitem", { name: "Drop connection" }).click();
    const dialog = page.getByRole("dialog", { name: "Drop crm_pg?" });
    await dialog.getByRole("button", { name: "Drop connection" }).click();
    await expect(dialog.getByRole("alert")).toHaveText(
      "These catalogs read through this connection: crm. Drop them first.",
    );
    await dialog.getByRole("button", { name: "Drop connection" }).click();
    await expect(page).toHaveURL(/\/w\/acme\/catalog$/);
    const drops = stubs.sent.filter((s) => s.method === "DELETE");
    expect(drops).toHaveLength(2);
    expect(drops[0]?.request.headers()["if-match"]).toContain("1");
  });

  test("a connection that is gone or out of sight says so, on its page and on its form", async ({ page }) => {
    await open(page, "/w/acme/catalog/__connections/con_gone", {
      [`GET ${W}/connections/con_gone`]: refusal(404, "not_found"),
    });
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Connection not found, or you cannot see it");
    await page.goto("/w/acme/catalog/__connections/con_gone/edit");
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Connection not found, or you cannot see it");
    await expect(page.getByRole("textbox", { name: "Host" })).toHaveCount(0);
  });

  test("a person who may only use a connection cannot edit, replace or drop", async ({ page }) => {
    const options = { host: "db.example.com", port: 5432, database: "app" };
    await open(page, "/w/acme/catalog/__connections/con_crm", {
      [`GET ${W}/connections/con_crm`]: { json: { ...CONNECTION, options, secret_refs: {} } },
    });
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("crm_pg");
    const main = page.getByRole("main");
    await expect(main.getByRole("link", { name: "Edit" })).toHaveCount(0);
    await expect(main.getByRole("button", { name: /crm_pg|Replace/ })).toHaveCount(0);
    await expect(main.getByRole("heading", { name: "Secrets" })).toHaveCount(0);
    await page.goto("/w/acme/catalog/__connections/con_crm/edit");
    await expect(page.getByText("You cannot change this connection")).toBeVisible();
    await expect(field(page, "Host")).toHaveCount(0);
  });

  test("tables with the database's estimates, then a table's columns", async ({ page }) => {
    await open(page, "/w/acme/catalog/__database/crm/sales", {
      ...CRM,
      [`GET ${W}/catalogs/cat_crm/schemas/sales/tables/orders`]: {
        json: {
          id: "orders",
          name: "orders",
          kind: "table",
          estimated_rows: 120000,
          has_primary_key: true,
          columns: [{ name: "id", type: "BIGINT", nullable: false, comment: "The order's number.", key_position: 1 }],
        },
      },
    });
    const rows = page.getByRole("table", { name: "Tables" }).locator("tbody tr");
    await expect(rows.first()).toContainText("About 120,000");
    await expect(rows.nth(1)).toContainText("No primary key");
    await page.getByRole("link", { name: "orders" }).click();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("orders");
    const steps = page
      .getByRole("main")
      .getByRole("navigation")
      .filter({ has: page.getByRole("link", { name: "sales", exact: true }) });
    await expect(steps.getByRole("link")).toHaveText(["Catalog", "crm", "sales"]);
    await expect(page.locator(".k-facts")).toContainText("About 120,000");
    await expect(page.getByRole("link", { name: "Query", exact: true })).toHaveAttribute("href", /\/sql\/?\?from=/);
    await expect(page.getByRole("cell", { name: "BIGINT" })).toBeVisible();
    await expect(page.getByText("Primary key", { exact: true })).toBeVisible();
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
  });

  test("a table whose columns the caller may not read says so", async ({ page }) => {
    await open(page, "/w/acme/catalog/__database/crm/sales/orders", {
      ...CRM,
      [`GET ${W}/catalogs/cat_crm/schemas/sales/tables/orders`]: {
        json: { id: "orders", name: "orders", kind: "table", has_primary_key: true },
      },
    });
    await expect(page.getByText("but not its columns")).toBeVisible();
    await expect(page.getByRole("region", { name: "Columns" })).toHaveCount(0);
  });

  test("a list the database had to cut says so", async ({ page }) => {
    await open(page, "/w/acme/catalog/__database/crm/sales", {
      ...CRM,
      [`GET ${W}/catalogs/cat_crm/schemas/sales/tables`]: {
        json: { items: [{ id: "orders", name: "orders", kind: "table", has_primary_key: true }], truncated: true },
      },
    });
    await expect(page.getByText("more tables than one list can hold")).toBeVisible();
  });

  test("a cut list with nothing the reader may see does not say the schema is empty", async ({ page }) => {
    await open(page, "/w/acme/catalog/__database/crm/sales", {
      ...CRM,
      [`GET ${W}/catalogs/cat_crm/schemas/sales/tables`]: { json: { items: [], truncated: true } },
    });
    await expect(page.getByText("more tables than one list can hold")).toBeVisible();
    await expect(page.getByText(DB_NOTHING)).toHaveCount(0);
  });

  test("when nothing could read the database, the page says so and offers to try again", async ({ page }) => {
    await open(page, "/w/acme/catalog/__database/crm", {
      ...CRM,
      [`GET ${W}/catalogs/cat_crm/schemas`]: refusal(409, "not_ready"),
    });
    await expect(page.getByRole("heading", { name: "crm cannot be read now" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Try again" })).toBeVisible();
  });

  test("reading the lists again says when, and that a refresh just ran", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/__database/crm", {
      ...CRM,
      [`POST ${W}/catalogs/cat_crm:refresh`]: { json: { generation: 3, refreshed_at: NOW, refreshed: false } },
    });
    const lists = () => stubs.sent.filter((s) => s.path === `${W}/catalogs/cat_crm/schemas`).length;
    await expect.poll(lists).toBe(1);
    await page.getByRole("button", { name: "Read the lists again" }).click();
    await expect(page.getByText("A table made since then may be missing.")).toBeVisible();
    await expect.poll(lists).toBe(2);
  });

  test("the explorer marks the database and lists connections; a typed address ends on its own page", async ({
    page,
  }) => {
    const all = { ...ONE, ...CRM, [`GET ${W}/catalogs`]: { json: { items: [FOREIGN] } } };
    await open(page, "/w/acme/catalog", all);
    await expect(page.getByRole("table", { name: "Catalogs" })).toContainText("External database");
    await expect(
      page.getByRole("table", { name: "Catalogs" }).getByRole("link", { name: "crm", exact: true }),
    ).toHaveAttribute("href", "/w/acme/catalog/__database/crm");
    await expect(page.getByRole("link", { name: "crm_pg" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/__connections/con_crm",
    );
    await page.goto("/w/acme/catalog/crm");
    await expect(page).toHaveURL(/\/catalog\/__database\/crm$/);
  });

  test("the SQL editor's tree opens the database by name", async ({ page }) => {
    await open(page, "/w/acme/sql", { ...CRM, [`GET ${W}/catalogs`]: { json: { items: [FOREIGN] } } });
    const tree = page.getByRole("tree");
    await tree.getByText("crm", { exact: true }).click();
    await tree.getByText("sales", { exact: true }).click();
    await expect(tree.getByText("orders", { exact: true })).toBeVisible();
  });

  test("a database nobody can see says so", async ({ page }) => {
    // The lookup answers 404 when no visible catalog has the name, never an empty list.
    const notFound = { error: { code: "not_found", message: "Not found.", support_id: "s" } };
    await open(page, "/w/acme/catalog/__database/gone", { [`GET ${W}/lookup`]: { status: 404, json: notFound } });
    await expect(page.getByRole("button", { name: /Try again|Retry/ })).toHaveCount(0);
    await expect(page.getByText(DB_NOTHING)).toBeVisible();
  });
});

test.describe("copy tables of a registered database on a schedule", () => {
  const JOBS = `POST ${W}/jobs`;
  const COPIER: Overrides = {
    ...CRM,
    ...searched(false, ["sch_raw", "schema", "main.raw"], ["tbl_raw", "table", "main.raw.raw_orders"]),
    [`GET ${W}/me/capabilities`]: { json: CAPABILITIES_CREATE_JOB },
    [`GET ${W}/catalogs/cat_crm/schemas/sales/tables/orders`]: {
      json: {
        id: "orders",
        name: "orders",
        kind: "table",
        columns: [
          { name: "id", type: "bigint", nullable: false, key_position: 1 },
          { name: "note", type: "text", nullable: true },
          { name: "created_at", type: "timestamp with time zone", nullable: false },
        ],
      },
    },
    [`GET ${W}/catalogs/cat_crm/schemas/sales/tables/log`]: { json: { id: "log", name: "log", kind: "table" } },
    [JOBS]: refusal(503, "unavailable"),
  };
  const sentJobs = (stubs: Awaited<ReturnType<typeof open>>) =>
    stubs.sent.filter((s) => s.method === "POST" && s.path === `${W}/jobs`).map((s) => s.request.postDataJSON());
  const into = (page: Page) => page.getByRole("combobox", { name: "Put them in" });
  async function chooseRaw(page: Page) {
    await into(page).fill("raw");
    await expect(page.getByRole("option")).toHaveCount(1);
    await page.getByRole("option", { name: "main.raw" }).click();
  }

  test("a schema's page leads to it, and the job replaces the chosen copies every day", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/__database/crm/sales", COPIER);
    await page.getByRole("link", { name: "Copy tables" }).click();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Copy tables");
    await expect(page.getByText("About 120 thousand rows")).toBeVisible();
    await page.getByRole("checkbox", { name: "orders" }).check();
    await page.getByRole("checkbox", { name: "log" }).check();
    await chooseRaw(page);
    await page.getByLabel("At, UTC").fill("03:30");
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
    await page.getByRole("button", { name: "Copy 2 tables" }).click();
    await expect(page.getByText("The job was not created")).toBeVisible();
    expect(sentJobs(stubs)[0]).toMatchObject({
      name: "Copy crm.sales",
      definition: {
        tasks: [
          {
            kind: "ingest",
            ingest: {
              source: { catalog: "crm" },
              into: "main.raw",
              streams: [
                { table: "sales.orders", mode: "full" },
                { table: "sales.log", mode: "full" },
              ],
            },
          },
        ],
        triggers: [{ kind: "cron", expression: "30 3 * * *", time_zone: "UTC", overlap: "skip" }],
      },
    });
    await expect(page.getByRole("checkbox", { name: "orders" })).toBeChecked();
  });

  test("adding only new rows asks for a column that grows, and a hidden table says why not", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/__database/crm/sales?copy", COPIER);
    await page.getByRole("checkbox", { name: "orders" }).check();
    await chooseRaw(page);
    await page.getByRole("radio", { name: "Add only new rows" }).check();
    const column = page.getByRole("combobox", { name: "New rows of orders by" });
    await expect(column.getByRole("option")).toHaveText(["Choose a column", "id", "created_at"]);
    await page.getByRole("button", { name: "Copy 1 table" }).click();
    await expect(column).toBeFocused();
    expect(sentJobs(stubs)).toEqual([]);
    await column.selectOption("id");
    await page.getByRole("checkbox", { name: "log" }).check();
    await expect(page.getByText("You cannot see the columns of log.")).toBeVisible();
    await page.getByRole("checkbox", { name: "log" }).uncheck();
    await page.getByRole("button", { name: "Copy 1 table" }).click();
    await expect.poll(() => sentJobs(stubs).length).toBe(1);
    expect(sentJobs(stubs)[0].definition.tasks[0].ingest.streams).toEqual([
      { table: "sales.orders", mode: "append", cursor: "id", late_rows: "accepted" },
    ]);
  });

  test("nothing chosen is said at its field, and a name in use at the name", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/__database/crm/sales?copy", {
      ...COPIER,
      [JOBS]: {
        status: 409,
        json: { error: { code: "conflict", class: "KRISHIV_JOB_NAME_TAKEN", message: "taken", support_id: "s1" } },
      },
    });
    await page.getByRole("button", { name: "Copy tables" }).click();
    await expect(page.getByRole("checkbox", { name: "orders" })).toBeFocused();
    await expect(page.getByText("Choose at least one table.")).toBeVisible();
    await expect(page.getByText("Choose a schema from the list.")).toBeVisible();
    expect(sentJobs(stubs)).toEqual([]);
    await page.getByRole("checkbox", { name: "orders" }).check();
    await chooseRaw(page);
    await page.getByRole("button", { name: "Copy 1 table" }).click();
    await expect(page.getByText("A job already has this name.")).toBeVisible();
    await expect(field(page, "Job name")).toBeFocused();
    await field(page, "Job name").fill("Copy of sales");
    await expect(page.getByText("A job already has this name.")).toHaveCount(0);
  });

  test("a person who may not create a job is not offered a copy", async ({ page }) => {
    await open(page, "/w/acme/catalog/__database/crm/sales?copy", CRM);
    await expect(page.getByRole("table", { name: "Tables" })).toBeVisible();
    await expect(page.getByText("Copy tables")).toHaveCount(0);
  });
});
