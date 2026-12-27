// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Computes: create XS with an idle stop, stop a running compute, a viewer sees no Stop; the list's states and
// filters; the detail's Connect snippets, sessions (polled) and the edit form's merge patch with If-Match.
import { expect, test, type Page, type Request } from "@playwright/test";
import { SERVED, type ServedPart } from "../src/lib/computes/served";
import {
  CAPABILITIES_CREATE_COMPUTE,
  COMPUTES,
  NOW,
  SESSIONS,
  SETTINGS,
  SIZES,
  stubApi,
  WORKLOAD,
  type Overrides,
} from "./stubs";
import { fitsEverywhere } from "./widths";

/** Skips a test of a part the server does not answer yet; RT2-j opens the part in `SERVED`, and its tests run again. */
const notYet = (part: ServedPart) => test.skip(!SERVED[part], `RT2-j: the server does not answer ${part} yet`);

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

/** One of the compute's views: the tabs are links in a navigation. */
const tabOf = (page: Page, name: string | RegExp) =>
  page.getByRole("navigation", { name: "Compute views" }).getByRole("link", { name });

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

test("a viewer sees no Stop and no Start (hidden means absent)", async ({ page }) => {
  await open(page, "/w/acme/computes", viewer);
  await expect(page.getByRole("link", { name: "etl-m" })).toBeVisible();
  await expect(page.getByRole("button", { name: /^(Stop|Start)/ })).toHaveCount(0);
  await page.getByRole("link", { name: "etl-m" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("etl-m");
  await expect(page.getByRole("button", { name: /^(Stop|Start)$/ })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "More actions: etl-m" })).toHaveCount(0);
  await tabOf(page, "Settings").click();
  await expect(page.getByRole("heading", { name: "Settings" })).toBeVisible();
  await expect(page.getByRole("link", { name: "Edit settings" })).toHaveCount(0);
});

test("stop a running compute: the confirm says queries finish first, then :stop", async ({ page }) => {
  const stubs = await open(page, "/w/acme/computes");
  await page.getByRole("button", { name: "Stop etl-m" }).click();
  const dialog = page.getByRole("dialog", { name: "Stop etl-m?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("1 running query finishes first.");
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

test("create XS with an idle stop: POST with an Idempotency-Key, then its page", async ({ page }) => {
  const created = { ...COMPUTES.items[2], id: "cmp-9", name: "reports-s", size: "XS", idle_timeout: 900 };
  const stubs = await open(page, "/w/acme/computes", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_CREATE_COMPUTE },
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes": { status: 201, json: created },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/reports-s": { json: created },
  });
  await page.getByRole("link", { name: "New compute" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("New compute");
  // The safe defaults: the first size, 30 minutes, stable, a local process.
  await expect(page.getByLabel("Size", { exact: true })).toHaveValue("XS");
  await expect(page.getByRole("radio", { name: "30 minutes" })).toBeChecked();
  await page.getByRole("button", { name: "Create compute" }).click();
  await expect(page.getByText("Enter a name.")).toBeVisible();
  await expect(page.getByLabel("Name", { exact: true })).toBeFocused();
  await page.getByLabel("Name", { exact: true }).fill("reports-s");
  await page.getByRole("radio", { name: "15 minutes" }).check();
  await page.getByRole("button", { name: "Create compute" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/computes\/reports-s$/);
  const post = stubs.sent.find(
    (s) => s.method === "POST" && s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes",
  );
  expect(post).toBeDefined();
  expect(post?.request.headers()["idempotency-key"]).toMatch(/^[0-9a-f-]{36}$/);
  expect(post?.request.postDataJSON()).toEqual({
    name: "reports-s",
    size: "XS",
    kind: "shared",
    backend: "local",
    idle_timeout: 900,
    engine_setting: "stable",
    limits: { concurrency: null, memory_per_query_bytes: null, time_limit_seconds: null },
  });
});

test("a taken name is shown on the name field", async ({ page }) => {
  await open(page, "/w/acme/computes/new", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_CREATE_COMPUTE },
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes": {
      status: 409,
      json: { error: { code: "KRISHIV_COMPUTE_NAME_TAKEN", message: "taken", support_id: "req_2" } },
    },
  });
  await page.getByLabel("Name", { exact: true }).fill("etl-m");
  await page.getByRole("button", { name: "Create compute" }).click();
  await expect(page.getByText("A compute with this name exists in this workspace.")).toBeVisible();
  await expect(page.getByLabel("Name", { exact: true })).toHaveAttribute("aria-invalid", "true");
  await expect(page.getByLabel("Name", { exact: true })).toBeFocused(); // the save's answer takes focus, not the body
});

test("a refusal of a field in the closed section opens it and takes the focus", async ({ page }) => {
  await open(page, "/w/acme/computes/new", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_CREATE_COMPUTE },
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes": {
      status: 422,
      json: {
        error: {
          code: "KRISHIV_COMPUTE_ENGINE_VERSION_UNAVAILABLE",
          message: "Version 0.3.9 is not available.",
          support_id: "req_3",
        },
      },
    },
  });
  await page.getByLabel("Name", { exact: true }).fill("reports-s");
  const section = page.getByRole("heading", { name: "Engine, limits and where it runs" });
  await section.click();
  await page.getByRole("radio", { name: "Pin a version" }).check();
  const version = page.getByLabel("Version", { exact: true });
  await version.fill("0.3.9");
  await section.click();
  await expect(version).toBeHidden();
  await page.getByRole("button", { name: "Create compute" }).click();
  await expect(page.getByText("Version 0.3.9 is not available.")).toBeVisible();
  await expect(version).toBeFocused();
});

test("a save sent with Enter in another field still moves focus to the field in error", async ({ page }) => {
  await open(page, "/w/acme/computes/new", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_CREATE_COMPUTE },
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes": {
      status: 409,
      json: { error: { code: "KRISHIV_COMPUTE_NAME_TAKEN", message: "taken", support_id: "req_2" } },
    },
  });
  await page.getByLabel("Name", { exact: true }).fill("etl-m");
  // "Queries at once" is in the closed "Engine, limits and where it runs" panel: open it, so Enter is sent from
  // that field and not from Name, which the fill above focused.
  await page.getByRole("heading", { name: "Engine, limits and where it runs" }).click();
  const other = page.getByLabel("Queries at once", { exact: true });
  await other.focus();
  await expect(other).toBeFocused();
  await other.press("Enter");
  await expect(page.getByText("A compute with this name exists in this workspace.")).toBeVisible();
  await expect(page.getByLabel("Name", { exact: true })).toBeFocused();
});

test("without CREATE COMPUTE the form says so", async ({ page }) => {
  await open(page, "/w/acme/computes/new");
  await expect(page.getByText("You cannot create computes in this workspace.")).toBeVisible();
  await expect(page.getByRole("button", { name: "Create compute" })).toHaveCount(0);
});

test("compute detail: header, state and the Connect snippets without a password", async ({ page }) => {
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  await open(page, "/w/acme/computes/etl-m");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("etl-m");
  await expect(page.locator(".k-title-row")).toContainText("Running");
  await expect(page.locator(".k-facts")).toHaveText(/Size\s*M, 16 vCPU, 64 GiB\s*Queries.*Engine\s*0\.4\.0/s);
  await expect(page.getByText("3 h 39 min")).toBeVisible();
  await expect(page.getByText("1 running, 1 queued")).toBeVisible();
  const snippet = page.getByLabel("PySpark snippet");
  await expect(snippet).toContainText('"sc://c3xq7.w7k2q.local.krishiv.example.com:443/;use_ssl=true;token="');
  await page.getByRole("button", { name: "Copy", exact: true }).click();
  await expect(page.getByRole("button", { name: "Copied" })).toBeVisible();
  expect(await page.evaluate(() => navigator.clipboard.readText())).toContain("SparkSession.builder.remote(");
  await page.getByRole("button", { name: "JDBC" }).click();
  await expect(page.getByLabel("JDBC snippet")).toContainText(
    "jdbc:arrow-flight-sql://c3xq7-f.w7k2q.local.krishiv.example.com:443/",
  );
  await expect(page.getByLabel("JDBC snippet")).not.toContainText(/password/i);
  // No MCP address in the workspace: no MCP snippet.
  await expect(page.getByRole("button", { name: "MCP" })).toHaveCount(0);
});

test("router off: a member's own address, only the clients it publishes, and why", async ({ page }) => {
  // computes: router off, endpoints are host:port with port null; Flight SQL unpublished, loopback only.
  const off = {
    ...COMPUTES.items[0],
    wake: null,
    endpoints: { spark_connect: "127.0.0.1:15002", flight_sql: null, port: null, tls_root: "platform" },
    endpoints_note: "loopback_only",
  };
  await open(page, "/w/acme/computes/etl-m", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m": { json: off },
  });
  await expect(page.getByLabel("PySpark snippet")).toContainText('"sc://127.0.0.1:15002/;use_ssl=true;token="');
  await expect(page.getByRole("button", { name: "JDBC" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Flight SQL" })).toHaveCount(0);
  await expect(page.getByText("These addresses work only on the machine the compute runs on.")).toBeVisible();
});

test("install roots: a download and snippets that trust them for the one connection", async ({ page }) => {
  notYet("roots");
  const off = {
    ...COMPUTES.items[0],
    wake: null,
    endpoints: { spark_connect: "10.0.0.7:15002", flight_sql: "10.0.0.7:32010", port: null, tls_root: "platform" },
    endpoints_note: null,
  };
  await open(page, "/w/acme/computes/etl-m", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m": { json: off },
  });
  const link = page.getByRole("link", { name: "Download the install's roots" });
  await expect(link).toHaveAttribute("href", "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/trust-roots.pem");
  await expect(link).toHaveAttribute("download", "krishiv-roots.pem");
  await expect(page.getByLabel("PySpark snippet")).toContainText("root_certificates=ROOTS");
  await page.getByRole("button", { name: "JDBC" }).click();
  await expect(page.getByLabel("JDBC snippet")).toContainText("&tlsRootCerts=/path/to/krishiv-roots.pem");
});

test("install roots the server does not serve yet: no download; the note says whom to ask", async ({ page }) => {
  const off = {
    ...COMPUTES.items[0],
    wake: null,
    endpoints: { spark_connect: "10.0.0.7:15002", flight_sql: "10.0.0.7:32010", port: null, tls_root: "platform" },
    endpoints_note: null,
  };
  const stubs = await open(page, "/w/acme/computes/etl-m", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m": { json: off },
  });
  // Runs either way: closed, no link leads to the roots and the note says to ask for them; open, the test above
  // checks the download. The snippets need the roots in both cases.
  await expect(page.getByRole("link", { name: "Download the install's roots" })).toHaveCount(SERVED.roots ? 1 : 0);
  await expect(page.getByText("Ask your administrator for this file.", { exact: false })).toHaveCount(
    SERVED.roots ? 0 : 1,
  );
  await expect(page.getByLabel("PySpark snippet")).toContainText("root_certificates=ROOTS");
  expect(stubs.sent.some((s) => s.path.endsWith("/trust-roots.pem"))).toBe(false);
});

test("a registered compute: its own address, its admin's certificate, no roots download", async ({ page }) => {
  const reg = {
    ...COMPUTES.items[0],
    backend: "registered",
    wake: null,
    endpoints: {
      spark_connect: "spark.corp.example:15002",
      flight_sql: "spark.corp.example:32010",
      port: null,
      tls_root: "admin",
    },
    endpoints_note: null,
  };
  await open(page, "/w/acme/computes/etl-m", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m": { json: reg },
  });
  await expect(page.getByLabel("PySpark snippet")).toContainText(
    '"sc://spark.corp.example:15002/;use_ssl=true;token="',
  );
  await expect(page.getByText("This server's certificate is its administrator's.", { exact: false })).toBeVisible();
  await expect(page.getByRole("link", { name: "Download the install's roots" })).toHaveCount(0);
});

test("a registered compute out of reach: why, its registered address, no Workload", async ({ page }) => {
  const reg = {
    ...COMPUTES.items[0],
    backend: "registered",
    state: "unreachable",
    health_reason: "connection_refused",
    wake: null,
    endpoints: { spark_connect: "spark.corp.example:15002", flight_sql: null, port: null, tls_root: "admin" },
    endpoints_note: "not_registered",
  };
  const stubs = await open(page, "/w/acme/computes/etl-m?tab=workload", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m": { json: reg },
  });
  await expect(page.getByText("Unreachable", { exact: true }).first()).toBeVisible();
  await expect(
    page.getByRole("status").filter({ hasText: "cannot reach this server: connection refused" }),
  ).toBeVisible();
  await expect(page.getByText("registered no Flight SQL address", { exact: false })).toBeVisible();
  await expect(page.getByLabel("PySpark snippet")).toContainText("spark.corp.example:15002");
  await expect(tabOf(page, "Workload")).toHaveCount(0);
  await expect(tabOf(page, "Overview")).toHaveAttribute("aria-current", "page");
  // Says why a tab is missing only for the tabs a managed compute has.
  await expect(page.getByText("does not read a registered server's Sessions", { exact: false })).toHaveCount(
    SERVED.sessions ? 1 : 0,
  );
  expect(stubs.sent.some((s) => /\/(workload|sessions)$/.test(s.path))).toBe(false);
});

test("workload: a starting compute reads nothing; a 409 from a compute that just stopped reads as stopped", async ({
  page,
}) => {
  notYet("workload");
  const starting = { ...COMPUTES.items[0], state: "starting" };
  const stubs = await open(page, "/w/acme/computes/etl-m?tab=workload", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m": { json: starting },
  });
  await expect(page.getByText("Shown while it runs; it is Starting now.")).toBeVisible();
  expect(stubs.sent.some((s) => s.path.endsWith("/workload"))).toBe(false);
  await open(page, "/w/acme/computes/etl-m?tab=workload", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m/workload": {
      status: 409,
      json: {
        error: {
          code: "KRISHIV_COMPUTE_NOT_RUNNING",
          class: "conflict",
          message: "The compute is not running.",
          parameters: { state: "stopped" },
          support_id: "4bf92f35",
        },
      },
    },
  });
  await expect(page.getByText("It is stopped, so no queries are admitted.")).toBeVisible();
});

test("no client address: the panel says why and offers no snippet", async ({ page }) => {
  const none = {
    ...COMPUTES.items[0],
    wake: null,
    endpoints: { spark_connect: null, flight_sql: null, port: null, tls_root: "platform" },
    endpoints_note: "no_client_address",
  };
  await open(page, "/w/acme/computes/etl-m", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m": { json: none },
  });
  await expect(page.getByText("gives clients no address for this compute", { exact: false })).toBeVisible();
  await expect(page.getByRole("button", { name: "PySpark" })).toHaveCount(0);
  await expect(page.getByRole("link", { name: "Download the install's roots" })).toHaveCount(0);
});

test("sessions poll every 10 s while visible, and End closes one", async ({ page }) => {
  notYet("sessions");
  const stubs = await open(page, "/w/acme/computes/etl-m?tab=sessions");
  const grid = page.getByRole("region", { name: "Sessions" });
  await expect(grid.getByRole("row")).toHaveCount(4);
  await expect(grid.getByRole("row").nth(1)).toContainText("nightly-stats (job)");
  await expect(grid.getByRole("row").nth(2)).toContainText("4 min");
  const reads = () =>
    stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m/sessions").length;
  const first = reads();
  await page.clock.runFor(10_500);
  await expect.poll(reads).toBeGreaterThan(first);
  await grid.getByRole("button", { name: "End the session of Arjun Rao" }).click();
  await expect
    .poll(() => stubs.sent.some((s) => s.method === "POST" && s.path.endsWith("/sessions/s-2:close")))
    .toBe(true);
});

test("workload: groups under their parents, limits, a count at its limit, hidden counters", async ({ page }) => {
  notYet("workload");
  const stubs = await open(page, "/w/acme/computes/etl-m?tab=workload");
  const grid = page.getByRole("region", { name: "Resource groups" });
  const rows = grid.getByRole("row");
  await expect(rows).toHaveCount(4);
  await expect(rows.nth(1).getByRole("cell").nth(0)).toHaveText("root");
  await expect(rows.nth(1).getByRole("cell").nth(3)).toHaveText("—");
  await expect(rows.nth(1).getByRole("cell").nth(5)).toHaveText("—");
  await expect(rows.nth(2).getByRole("cell").nth(0)).toHaveText("etl");
  await expect(rows.nth(2).getByRole("cell").nth(2)).toHaveText("Fair, weight 3");
  await expect(rows.nth(2).getByRole("cell").nth(3)).toHaveText("1 / 1 at the limit");
  await expect(rows.nth(2).getByRole("cell").nth(5)).toHaveText("6 GiB / 32 GiB");
  await expect(rows.nth(3).getByRole("cell").nth(2)).toHaveText("By priority, 5");
  await expect(rows.nth(3).getByRole("cell").nth(4)).toHaveText("0 / 0 at the limit");
  await expect(rows.nth(3).getByRole("cell").nth(7)).toContainText("12 GiB / 100 GiB");
  const reads = () =>
    stubs.sent.filter((s) => s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m/workload").length;
  const first = reads();
  await page.clock.runFor(10_500);
  await expect.poll(reads).toBeGreaterThan(first);
});

test("workload: stopped says so without a read; an engine without the view names the version", async ({ page }) => {
  notYet("workload");
  const stubs = await open(page, "/w/acme/computes/bi?tab=workload");
  await expect(page.getByText("It is stopped, so no queries are admitted.")).toBeVisible();
  expect(stubs.sent.some((s) => s.path.endsWith("/workload"))).toBe(false);
  await open(page, "/w/acme/computes/etl-m?tab=workload", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m/capabilities": {
      json: { views: { sessions: { available: true }, workload: { available: false, since: "0.5.0" } } },
    },
  });
  await expect(page.getByText("This compute's engine has no Workload view; engine 0.5.0 adds it.")).toBeVisible();
});

test("workload: no groups configured says every query is admitted as it arrives", async ({ page }) => {
  notYet("workload");
  await open(page, "/w/acme/computes/etl-m?tab=workload", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m/workload": { json: { items: [] } },
  });
  await expect(page.getByRole("heading", { name: "No resource groups" })).toBeVisible();
});

test("a stopped compute has no sessions to show and offers Start", async ({ page }) => {
  notYet("sessions");
  const stubs = await open(page, "/w/acme/computes/bi?tab=sessions");
  await expect(page.getByText("It is stopped, so it has no sessions.")).toBeVisible();
  await expect(page.getByRole("button", { name: "Start" })).toBeVisible();
  expect(stubs.sent.some((s) => s.path.endsWith("/bi/sessions"))).toBe(false);
});

test("an engine too old for the sessions view says which version adds it", async ({ page }) => {
  notYet("sessions");
  await open(page, "/w/acme/computes/etl-m?tab=sessions", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m/capabilities": {
      json: { views: { sessions: { available: false, since: "0.5.0" } } },
    },
  });
  await expect(page.getByText("This compute's engine has no Sessions view; engine 0.5.0 adds it.")).toBeVisible();
});

test("a stopped compute says it is stopped, also when its engine is too old for the view", async ({ page }) => {
  notYet("sessions");
  const old = {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/bi/capabilities": {
      json: {
        views: { sessions: { available: false, since: "0.5.0" }, workload: { available: false, since: "0.5.0" } },
      },
    },
  };
  await open(page, "/w/acme/computes/bi?tab=sessions", old);
  const said = page.getByText("It is stopped, so it has no sessions.");
  await expect(said).toBeVisible();
  await expect(page.getByText("engine 0.5.0 adds it", { exact: false })).toHaveCount(0);
  // The words keep the card's padding: only a table touches its edge.
  await expect(page.locator(".k-panel-body", { has: said })).toHaveCSS("padding-left", "16px");
  if (!SERVED.workload) return;
  await open(page, "/w/acme/computes/bi?tab=workload", old);
  await expect(page.getByText("It is stopped, so no queries are admitted.")).toBeVisible();
});

test("Overview leaves the Sessions card out when the engine does not serve the view", async ({ page }) => {
  notYet("sessions");
  const capabilities = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m/capabilities";
  const card = page.getByRole("heading", { level: 2, name: "Sessions" });
  await open(page, "/w/acme/computes/etl-m", {
    [capabilities]: { json: { views: { sessions: { available: true } } } },
  });
  await expect(card).toBeVisible();
  await open(page, "/w/acme/computes/etl-m", {
    [capabilities]: { json: { views: { sessions: { available: false, since: "0.5.0" } } } },
  });
  await expect(page.getByRole("heading", { level: 1, name: "etl-m" })).toBeVisible();
  await expect(card).toHaveCount(0);
});

test("the list's load header is in the text font", async ({ page }) => {
  await open(page, "/w/acme/computes");
  const font = (name: string) =>
    page.getByRole("columnheader", { name }).evaluate((th) => getComputedStyle(th).fontFamily);
  expect(await font("Running, queued")).toBe(await font("Compute"));
});

test("events list what happened", async ({ page }) => {
  notYet("events");
  await open(page, "/w/acme/computes/etl-m");
  await tabOf(page, "Events").click();
  await expect(page).toHaveURL(/\?tab=events$/);
  const grid = page.getByRole("region", { name: "Events" });
  await expect(grid.getByRole("row")).toHaveCount(3);
  await expect(grid.getByRole("row").nth(1)).toContainText("Started");
});

test("a tab is a link: its address opens it, and the open one is marked", async ({ page }) => {
  await open(page, "/w/acme/computes/etl-m?tab=settings");
  await expect(tabOf(page, "Settings")).toHaveAttribute("aria-current", "page");
  await expect(tabOf(page, "Overview")).toHaveAttribute("href", "/w/acme/computes/etl-m");
  await tabOf(page, "Overview").press("Enter");
  await expect(page).toHaveURL(/\/computes\/etl-m$/);
  await expect(tabOf(page, "Overview")).toHaveAttribute("aria-current", "page");
  await expect(tabOf(page, "Overview")).toBeFocused();
});

test("the Queries tab lists this compute's queries and leads to all of them", async ({ page }) => {
  const stubs = await open(page, "/w/acme/computes/etl-m?tab=queries");
  await expect(tabOf(page, "Queries")).toHaveAttribute("aria-current", "page");
  const all = page.getByRole("link", { name: "All queries, with filters" });
  await expect(all).toHaveAttribute("href", /\/w\/acme\/queries\?compute=/);
  const reads = stubs.sent
    .filter((s) => s.method === "GET" && s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries")
    .map((s) => new URL(s.request.url()).searchParams.get("compute"));
  expect(reads.length).toBeGreaterThan(0);
  expect(new Set(reads).size).toBe(1);
  expect(reads[0]).toBeTruthy();
});

test("a part the server does not answer yet has no tab, and its address opens Overview without a read", async ({
  page,
}) => {
  const closed = (["sessions", "workload", "events"] as const).filter((part) => !SERVED[part]);
  for (const part of closed) {
    const stubs = await open(page, `/w/acme/computes/etl-m?tab=${part}`);
    await expect(tabOf(page, "Overview")).toHaveAttribute("aria-current", "page");
    await expect(tabOf(page, new RegExp(`^${part}`, "i"))).toHaveCount(0);
    expect(stubs.sent.filter((s) => s.path.endsWith(`/etl-m/${part}`))).toEqual([]);
  }
});

test("edit sends only what changed, with If-Match", async ({ page }) => {
  const stubs = await open(page, "/w/acme/computes/etl-m/edit", {
    "PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m": {
      json: { ...COMPUTES.items[0], idle_timeout: null, generation: 8 },
    },
  });
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Edit etl-m");
  await expect(page.getByLabel("Size", { exact: true })).toBeDisabled();
  await expect(page.getByRole("radio", { name: "15 minutes" })).toBeChecked();
  await page.getByRole("radio", { name: /^Never/ }).check();
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/computes\/etl-m$/);
  const patch = stubs.sent.find((s) => s.method === "PATCH");
  expect(patch?.request.headers()["if-match"]).toBe('"7"');
  expect(patch?.request.postDataJSON()).toEqual({ idle_timeout: null });
});

const ETL = COMPUTES.items[0]!;
const CONFLICT = {
  status: 412,
  json: { error: { code: "conflict", message: "changed since read", support_id: "stub-412" } },
};

test("while a save is pending the fields take no typing, and come back with its answer", async ({ page }) => {
  await open(page, "/w/acme/computes/etl-m/edit");
  let answer: () => void = () => {};
  const held = new Promise<void>((resolve) => (answer = resolve));
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m", async (route) => {
    if (route.request().method() !== "PATCH") return route.fallback();
    await held;
    await route.fulfill(CONFLICT);
  });
  await page.getByRole("radio", { name: /^Never/ }).check();
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("button", { name: "Saving" })).toBeDisabled();
  await expect(page.getByRole("radio", { name: /^Never/ })).toBeDisabled();
  answer();
  await expect(page.getByRole("radio", { name: /^Never/ })).toBeEnabled();
});

/** Answers one method of etl-m in turn: each call takes the next answer (the last one repeats). Returns the
 * requests it answered (the stubs' `sent` does not see a route added after them). */
async function sequence(page: Page, method: string, answers: { status?: number; json: unknown }[]) {
  const seen: Request[] = [];
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m", async (route) => {
    if (route.request().method() !== method) return route.fallback();
    seen.push(route.request());
    const a = answers[Math.min(seen.length - 1, answers.length - 1)]!;
    await route.fulfill({ status: a.status ?? 200, json: a.json });
  });
  return seen;
}

test("after a save the list shows the new value (the whole compute branch is read again)", async ({ page }) => {
  let saved = false;
  const stubs = await open(page, "/w/acme/computes");
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes?*", async (route) => {
    if (!saved || new URL(route.request().url()).searchParams.get("usable") === "1") return route.fallback();
    await route.fulfill({
      json: { items: COMPUTES.items.map((c) => (c.name === "etl-m" ? { ...c, idle_timeout: null } : c)) },
    });
  });
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m", async (route) => {
    if (route.request().method() !== "PATCH") return route.fallback();
    saved = true;
    await route.fulfill({ json: { ...ETL, idle_timeout: null, generation: 8 } });
  });
  const row = page.getByRole("region", { name: "Computes" }).getByRole("row").nth(1);
  await expect(row.getByRole("cell").nth(4)).toHaveText("after 15 min");
  await page.goto("/w/acme/computes/etl-m/edit");
  await stubs.settled();
  await page.getByRole("radio", { name: /^Never/ }).check();
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/computes\/etl-m$/);
  await page.getByRole("main").getByRole("link", { name: "Computes", exact: true }).click();
  await expect(row.getByRole("cell").nth(4)).toHaveText("Never");
});

test("a 412 from a start between the open and the save is sent again on the new version", async ({ page }) => {
  await open(page, "/w/acme/computes/etl-m/edit");
  await sequence(page, "GET", [{ json: { ...ETL, state: "stopped", generation: 9 } }]);
  const patches = await sequence(page, "PATCH", [CONFLICT, { json: { ...ETL, idle_timeout: null, generation: 10 } }]);
  await page.getByRole("radio", { name: /^Never/ }).check();
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/computes\/etl-m$/);
  expect(patches.map((p) => p.headers()["if-match"])).toEqual(['"7"', '"9"']);
  expect(patches.map((p) => p.postDataJSON())).toEqual([{ idle_timeout: null }, { idle_timeout: null }]);
});

test("a 412 from a change to the same field keeps what was typed, names their value; the next save goes on the new version", async ({
  page,
}) => {
  await open(page, "/w/acme/computes/etl-m/edit");
  await sequence(page, "GET", [{ json: { ...ETL, idle_timeout: 3600, generation: 9 } }]);
  const patches = await sequence(page, "PATCH", [CONFLICT, { json: { ...ETL, idle_timeout: null, generation: 10 } }]);
  await page.getByRole("radio", { name: /^Never/ }).check();
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toHaveText(
    "Someone else changed these since you opened the page, and so did you: Stop when idle for: 1 hour. The form keeps your values: check them against theirs, then save again.",
  );
  await expect(page.getByRole("alert")).toBeFocused();
  await expect(page.getByRole("radio", { name: /^Never/ })).toBeChecked();
  expect(patches).toHaveLength(1);
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/computes\/etl-m$/);
  expect(patches).toHaveLength(2);
  expect(patches[1]?.headers()["if-match"]).toBe('"9"');
  expect(patches[1]?.postDataJSON()).toEqual({ idle_timeout: null });
});

test("a 412 from a change to a field this person did not touch shows it, and the next save sends only this person's change", async ({
  page,
}) => {
  await open(page, "/w/acme/computes/etl-m/edit");
  const theirs = { ...ETL, limits: { ...ETL.limits, concurrency: 12 }, generation: 9 };
  await sequence(page, "GET", [{ json: theirs }]);
  const patches = await sequence(page, "PATCH", [
    CONFLICT,
    { json: { ...theirs, idle_timeout: null, generation: 10 } },
  ]);
  await expect(page.getByLabel("Queries at once", { exact: true })).toHaveValue("8");
  await page.getByRole("radio", { name: /^Never/ }).check();
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toHaveText(
    "Someone else changed Queries at once since you opened the page: the form now shows their values, and your save leaves them as they are.",
  );
  await expect(page.getByLabel("Queries at once", { exact: true })).toHaveValue("12");
  await expect(page.getByRole("radio", { name: /^Never/ })).toBeChecked();
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/computes\/etl-m$/);
  expect(patches.map((p) => p.headers()["if-match"])).toEqual(['"7"', '"9"']);
  expect(patches[1]?.postDataJSON()).toEqual({ idle_timeout: null });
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
  await page.getByRole("button", { name: /Change compute$/ }).click();
  await expect(page.getByRole("menuitemradio", { name: /^late-page/ })).toBeVisible();
});

/** Answers `tab`'s list on etl-m page by page: `pages` maps the token sent ("" for none) to the answers in turn. */
async function paged(page: Page, tab: string, pages: Record<string, { status?: number; json: unknown }[]>) {
  const tokens: string[] = [];
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page);
  await page.route(`**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m/${tab}?*`, async (route) => {
    const token = new URL(route.request().url()).searchParams.get("page_token") ?? "";
    const nth = tokens.filter((t) => t === token).length;
    tokens.push(token);
    const answers = pages[token] ?? [];
    await route.fulfill(answers[Math.min(nth, answers.length - 1)] ?? { status: 500, json: {} });
  });
  await page.goto(`/w/acme/computes/etl-m?tab=${tab}`);
  return tokens;
}

/** A cursor whose member no longer takes new sessions. */
const STALE = {
  status: 400,
  json: {
    error: {
      code: "invalid_request",
      message: "The page token is no longer valid.",
      hint: "Start the list again without a page token.",
      details: [{ field: "page_token", problem: "is no longer valid" }],
      support_id: "4bf92f35",
    },
  },
};

test("sessions of two pages: every one is listed and counted", async ({ page }) => {
  notYet("sessions");
  const late = { ...SESSIONS.items[0]!, id: "s-9" };
  const tokens = await paged(page, "sessions", {
    "": [{ json: { items: SESSIONS.items, next_page_token: "p2" } }],
    p2: [{ json: { items: [late] } }],
  });
  const n = SESSIONS.items.length + 1;
  await expect(page.getByRole("region", { name: "Sessions" }).getByRole("row")).toHaveCount(n + 1);
  await expect(tabOf(page, /^Sessions/)).toContainText(String(n));
  expect(tokens.slice(0, 2)).toEqual(["", "p2"]);
});

test("workload of two pages shows every group; a stale page token reads again from the first page", async ({
  page,
}) => {
  notYet("workload");
  const late = { ...WORKLOAD.items.at(-1)!, group_id: "root.late" };
  const tokens = await paged(page, "workload", {
    "": [
      { json: { items: [WORKLOAD.items[0]], next_page_token: "old" } },
      { json: { items: WORKLOAD.items, next_page_token: "new" } },
    ],
    old: [STALE],
    new: [{ json: { items: [late] } }],
  });
  const rows = page.getByRole("region", { name: "Resource groups" }).getByRole("row");
  await expect(rows).toHaveCount(WORKLOAD.items.length + 2);
  await expect(rows.last().getByRole("cell").first()).toHaveText("late");
  expect(tokens.slice(0, 4)).toEqual(["", "old", "", "new"]);
});

test("workload: a page token stale a second time is an error, not a third read", async ({ page }) => {
  notYet("workload");
  const tokens = await paged(page, "workload", {
    "": [{ json: { items: WORKLOAD.items, next_page_token: "old" } }],
    old: [STALE],
  });
  await expect(page.getByText("The page token is no longer valid.")).toBeVisible();
  expect(tokens).toEqual(["", "old", "", "old"]);
});

test("delete asks for the name first", async ({ page }) => {
  const stubs = await open(page, "/w/acme/computes/bi", {
    "DELETE /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/bi": { status: 204 },
  });
  await page.getByRole("button", { name: "More actions: bi" }).click();
  await page.getByRole("menuitem", { name: "Delete" }).click();
  const dialog = page.getByRole("dialog", { name: "Delete bi?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog.getByRole("button", { name: "Delete" })).toBeDisabled();
  await dialog.getByLabel("Name of the compute").fill("bi");
  await dialog.getByRole("button", { name: "Delete" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/computes$/);
  const del = stubs.sent.find(
    (s) => s.method === "DELETE" && s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/bi",
  );
  expect(del?.request.headers()["if-match"]).toBe('"4"');
});

test("a compute that is not shared is not found", async ({ page }) => {
  await open(page, "/w/acme/computes/secret");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Compute not found");
});

test("the size list is the admin's (sizes not available are absent)", async ({ page }) => {
  await open(page, "/w/acme/computes/new", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_CREATE_COMPUTE },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/compute-sizes": {
      json: { items: SIZES.items.map((s) => ({ ...s, available: s.name !== "M" })) },
    },
  });
  await expect(page.getByLabel("Size", { exact: true }).getByRole("option")).toHaveText([
    "XS, 4 vCPU, 16 GiB",
    "S, 8 vCPU, 32 GiB",
  ]);
});

test("the frame's compute picker: default first, the choice kept per workspace, a link to the list", async ({
  page,
}) => {
  const stubs = await open(page, "/w/acme");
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
  await open(page, "/w/acme");
  const picker = page.getByRole("button", { name: /Change compute$/ });
  await expect(picker).toHaveAccessibleName("Compute: default, XS, Running. Change compute");
  const other = await context.newPage();
  await stubApi(other);
  await other.goto("/w/acme");
  await other.getByRole("button", { name: /Change compute$/ }).click();
  await other.getByRole("menuitemradio", { name: /^bi/ }).click();
  await expect(picker).toHaveAccessibleName(/^Compute: bi, .*Change compute$/);
});

const DEFAULT_SETTING = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/settings/compute.default";

test("the picker starts on the workspace's default compute until the person chooses one", async ({ page }) => {
  await open(page, "/w/acme", { [DEFAULT_SETTING]: { json: { ...SETTINGS["compute.default"], value: "cmp-1" } } });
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
  await page.goto("/w/acme");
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
    await open(page, "/w/acme", { [DEFAULT_SETTING]: answer });
    await expect(page.getByRole("button", { name: /Change compute$/ })).toHaveAccessibleName(
      "Compute: default, XS, Running. Change compute",
    );
  });
}

test("the picker shows the price an hour on cloud sizes and is absent without a usable compute", async ({ page }) => {
  const cloud = { items: SIZES.items.map((s) => ({ ...s, credits_per_hour: s.name === "M" ? 4 : 1 })) };
  await open(page, "/w/acme", { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/compute-sizes": { json: cloud } });
  await page.getByRole("button", { name: /Change compute$/ }).click();
  await expect(page.getByRole("menuitemradio", { name: /^etl-m/ })).toContainText("4 credits an hour");
  await open(page, "/w/acme", { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes": { json: { items: [] } } });
  await expect(page.getByRole("button", { name: /Change compute$/ })).toHaveCount(0);
});

test("a tab whose code does not load says so without reloading the page, and offers a reload", async ({ page }) => {
  notYet("workload");
  const isChunk = (url: URL) => url.pathname.startsWith("/_app/immutable/") && url.pathname.endsWith(".js");
  const loaded = new Set<string>();
  let failing = false;
  let refused = 0;
  await page.route(isChunk, async (route) => {
    const path = new URL(route.request().url()).pathname;
    if (!failing) loaded.add(path);
    if (loaded.has(path)) return route.continue();
    refused++;
    return route.abort();
  });
  await open(page, "/w/acme/computes/etl-m");
  await expect(tabOf(page, "Workload")).toBeVisible();
  failing = true;
  await tabOf(page, "Workload").click();
  await expect(page.getByRole("heading", { name: "This part of the page did not load" })).toBeVisible();
  expect(refused).toBe(1);
  failing = false;
  await page.getByRole("main").getByRole("button", { name: "Reload" }).click();
  await expect(page.getByRole("heading", { name: "Resource groups" })).toBeVisible();
});
