// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page of one compute: Overview, Connect, Events, its tabs and Delete.
import { expect, test } from "@playwright/test";
import { SERVED } from "../src/lib/computes/served";
import { COMPUTES, NOW } from "./stubs";
import { fitsEverywhere } from "./widths";
import { notYet, open, tabOf } from "./computes-page";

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

test("compute detail: a full collector buffer is warned about", async ({ page }) => {
  await open(page, "/w/acme/computes/etl-m", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m": {
      json: { ...COMPUTES.items[0], records_reason: "records_buffer_full" },
    },
  });
  const note = page.getByText("The records collector’s buffer is full");
  await expect(note).toBeVisible();
  await fitsEverywhere(page, note);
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

test("a stopped compute says it is stopped, not that its engine is too old", async ({ page }) => {
  notYet("sessions");
  await open(page, "/w/acme/computes/bi?tab=sessions", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/bi/capabilities": {
      json: {
        views: { sessions: { available: false, since: "0.5.0" }, workload: { available: false, since: "0.5.0" } },
      },
    },
  });
  await expect(page.getByText("It is stopped, so it has no sessions.")).toBeVisible();
  await expect(page.getByText("engine 0.5.0 adds it", { exact: false })).toHaveCount(0);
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
  const reads = () =>
    stubs.sent
      .filter((s) => s.method === "GET" && s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries")
      .map((s) => new URL(s.request.url()).searchParams.get("compute"));
  // The link shows before the list is asked for.
  await expect.poll(() => reads().length).toBeGreaterThan(0);
  expect(new Set(reads()).size).toBe(1);
  expect(reads()[0]).toBeTruthy();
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

test("delete asks for the name first", async ({ page }) => {
  const stubs = await open(page, "/w/acme/computes/bi", {
    "DELETE /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/bi": { status: 204 },
  });
  await page.getByRole("button", { name: "More actions: bi" }).click();
  await page.getByRole("menuitem", { name: "Delete" }).click();
  const dialog = page.getByRole("dialog", { name: "Delete bi?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("are then ended. Open results are lost.");
  await expect(dialog).toContainText("Its name is free again at once.");
  await expect(dialog.getByRole("button", { name: "Delete" })).toBeDisabled();
  await dialog.getByLabel("Name of the compute").fill("bi");
  await dialog.getByRole("button", { name: "Delete" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/computes$/);
  const del = stubs.sent.find(
    (s) => s.method === "DELETE" && s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/bi",
  );
  expect(del?.request.headers()["if-match"]).toBe('"4"');
});

test("deleting a registered server says that the server goes on", async ({ page }) => {
  await open(page, "/w/acme/computes/bi", {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/bi": {
      json: { ...COMPUTES.items.find((c) => c.name === "bi"), backend: "registered", wake: null },
    },
  });
  await page.getByRole("button", { name: "More actions: bi" }).click();
  await page.getByRole("menuitem", { name: "Delete" }).click();
  const dialog = page.getByRole("dialog", { name: "Delete bi?" });
  await expect(dialog).toContainText("The server itself and the queries on it go on.");
  await expect(dialog).not.toContainText("Open results are lost.");
});

test("a compute that is not shared is not found", async ({ page }) => {
  await open(page, "/w/acme/computes/secret");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Compute not found");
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
  // The area's menu is a part of its own: it is there before the rest is refused.
  await expect(page.getByRole("complementary", { name: "Settings" }).getByRole("link").first()).toBeVisible();
  failing = true;
  await tabOf(page, "Workload").click();
  await expect(page.getByRole("heading", { name: "This part of the page did not load" })).toBeVisible();
  expect(refused).toBe(1);
  failing = false;
  await page.getByRole("main").getByRole("button", { name: "Reload" }).click();
  await expect(page.getByRole("heading", { name: "Resource groups" })).toBeVisible();
});

test.describe("the reports of a registered compute", () => {
  const AT = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m";
  const registered = { ...COMPUTES.items[0], backend: "registered", wake: null };
  const TOKEN = { id: "crt_1", created_at: "2026-11-20T08:00:00Z", expires_at: null, last_used_at: null };
  const NEW = { ...TOKEN, id: "crt_2", created_at: NOW };
  const reports = {
    path: `${AT}/events:report`,
    last_report_at: null,
    taken_today: 0,
    not_taken_today: 0,
    gaps: 0,
    lost_bytes: 0,
  };

  test("a new token's secret is shown once, and a token is revoked after a question", async ({ page }) => {
    const stubs = await open(page, "/w/acme/computes/etl-m?tab=settings", {
      [`GET ${AT}`]: { json: registered },
      [`GET ${AT}/report-tokens`]: [
        { json: { items: [TOKEN], reports } },
        { json: { items: [NEW, TOKEN], reports } },
        { json: { items: [NEW], reports } },
      ],
      [`POST ${AT}/report-tokens`]: { status: 201, json: { token: NEW, secret: "krpt_test_only" } },
      [`DELETE ${AT}/report-tokens/crt_1`]: { status: 204 },
    });
    const panel = page.getByRole("region", { name: "Reports from this compute" });
    await expect(panel).toContainText(`${AT}/events:report`);
    await expect(panel).toContainText("None yet");
    const rows = panel.getByRole("region", { name: "Report tokens" }).getByRole("row");
    await expect(rows).toHaveCount(2);

    await panel.getByRole("button", { name: "New report token" }).click();
    await expect(panel.getByLabel("The new report token")).toHaveValue("krpt_test_only");
    await expect(panel.getByLabel("The new report token")).toBeFocused();
    await expect(rows).toHaveCount(3);
    await fitsEverywhere(page, panel);
    await panel.getByRole("button", { name: "Done" }).click();
    await expect(panel.getByLabel("The new report token")).toHaveCount(0);
    await expect(panel.getByRole("button", { name: "New report token" })).toBeFocused();

    await panel.getByRole("button", { name: /^Revoke the token created .*(Nov 20|20 Nov)/ }).click();
    const dialog = page.getByRole("dialog", { name: "Revoke this report token?" });
    await fitsEverywhere(page, dialog, { modal: true });
    expect(stubs.sent.filter((s) => s.method === "DELETE")).toHaveLength(0);
    await dialog.getByRole("button", { name: "Revoke" }).click();
    await expect(panel.getByText("The token was revoked.")).toBeVisible();
    await expect(rows).toHaveCount(2);
    expect(stubs.sent.filter((s) => s.method === "DELETE").map((s) => s.path)).toEqual([`${AT}/report-tokens/crt_1`]);
  });

  test("a compute the platform runs, or one the person cannot manage, has no reports panel", async ({ page }) => {
    for (const compute of [COMPUTES.items[0], { ...registered, privileges: ["USE"] }]) {
      const stubs = await open(page, "/w/acme/computes/etl-m?tab=settings", { [`GET ${AT}`]: { json: compute } });
      await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
      await expect(page.getByRole("heading", { name: "Reports from this compute" })).toHaveCount(0);
      expect(stubs.sent.some((s) => s.path.endsWith("/report-tokens"))).toBe(false);
    }
  });
});
