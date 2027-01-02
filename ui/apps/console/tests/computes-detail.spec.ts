// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page of one compute: how a program connects, what happened, the reports of a registered one, and Delete.
import { expect, test } from "@playwright/test";
import { COMPUTES, NOW } from "./stubs";
import { fitsEverywhere } from "./widths";
import { open } from "./computes-page";

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const ETL = `GET ${W}/computes/etl-m`;
const ROOTS = "Download krishiv-roots.pem";
const MOVES = "The address can change when the compute starts again: copy the code again then.";

test("the page says what the compute does now, and how a program connects", async ({ page }) => {
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  await open(page, "/w/acme/computes/etl-m");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("etl-m");
  await expect(page.getByText(/^Running since .+, 1 query runs and 1 waits$/)).toBeVisible();
  const code = page.getByLabel("Code for PySpark");
  await expect(code).toContainText('"sc://c3xq7.w7k2q.local.krishiv.example.com:443/;use_ssl=true;token="');
  await page.getByRole("button", { name: "Copy code" }).click();
  await expect(page.getByRole("status").filter({ hasText: "Copied" })).toBeVisible();
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(await code.textContent());

  // Each program has its own address, so a link can lead to it.
  const programs = page.getByRole("navigation", { name: "Program" });
  await programs.getByRole("link", { name: "JDBC" }).click();
  await expect(page).toHaveURL(/\?tab=jdbc$/);
  const jdbc = page.getByLabel("Code for JDBC");
  await expect(jdbc).toContainText("jdbc:arrow-flight-sql://c3xq7-f.w7k2q.local.krishiv.example.com:443/");
  await expect(jdbc).not.toContainText(/password/i);
  await expect(programs.getByRole("link", { name: "Python" })).toBeVisible();
  // The workspace has no address for AI agents.
  await expect(programs.getByRole("link", { name: "AI agent" })).toHaveCount(0);
});

test("an address behind a router stays, and the page does not say that it can change", async ({ page }) => {
  await open(page, "/w/acme/computes/etl-m");
  await expect(page.getByLabel("Code for PySpark")).toBeVisible();
  await expect(page.getByText(MOVES)).toHaveCount(0);
});

test("code that could not be copied is not said to be", async ({ page }) => {
  await open(page, "/w/acme/computes/etl-m");
  await page.evaluate(() => {
    Object.defineProperty(navigator, "clipboard", { value: { writeText: () => Promise.reject(new Error("no")) } });
  });
  await page.getByRole("button", { name: "Copy code" }).click();
  await expect(page.getByText("Copying did not work. Select the code and copy it.")).toBeVisible();
  await expect(page.getByText("Copied", { exact: true })).toHaveCount(0);
});

test("a full collector buffer is warned about", async ({ page }) => {
  await open(page, "/w/acme/computes/etl-m", {
    [ETL]: { json: { ...COMPUTES.items[0], records_reason: "records_buffer_full" } },
  });
  const note = page.getByText("The records collector’s buffer is full");
  await expect(note).toBeVisible();
  await fitsEverywhere(page, note);
});

test("without a router: the member's own address, only the programs it has one for, and why", async ({ page }) => {
  const off = {
    ...COMPUTES.items[0],
    wake: null,
    endpoints: { spark_connect: "127.0.0.1:15002", flight_sql: null, port: null, tls_root: "platform" },
    endpoints_note: "loopback_only",
  };
  await open(page, "/w/acme/computes/etl-m", { [ETL]: { json: off } });
  await expect(page.getByLabel("Code for PySpark")).toContainText('"sc://127.0.0.1:15002/;use_ssl=true;token="');
  // One program: nothing to choose.
  await expect(page.getByRole("navigation", { name: "Program" })).toHaveCount(0);
  await expect(page.getByText(MOVES)).toBeVisible();
  await expect(page.getByText("These addresses work only on the machine the compute runs on.")).toBeVisible();
});

test("a certificate that programs need: a download, and code that trusts it for the one connection", async ({
  page,
}) => {
  const off = {
    ...COMPUTES.items[0],
    wake: null,
    endpoints: { spark_connect: "10.0.0.7:15002", flight_sql: "10.0.0.7:32010", port: null, tls_root: "platform" },
    endpoints_note: null,
  };
  await open(page, "/w/acme/computes/etl-m", { [ETL]: { json: off } });
  const link = page.getByRole("link", { name: ROOTS });
  await expect(link).toHaveAttribute("href", `${W}/trust-roots.pem`);
  await expect(link).toHaveAttribute("download", "krishiv-roots.pem");
  await expect(page.getByLabel("Code for PySpark")).toContainText("root_certificates=ROOTS");
  await page.getByRole("link", { name: "JDBC" }).click();
  await expect(page.getByLabel("Code for JDBC")).toContainText("&tlsRootCerts=/path/to/krishiv-roots.pem");
});

test("a registered compute: its own address and its admin's certificate, and no engine to change", async ({ page }) => {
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
  await open(page, "/w/acme/computes/etl-m", { [ETL]: { json: reg } });
  await expect(page.getByLabel("Code for PySpark")).toContainText(
    '"sc://spark.corp.example:15002/;use_ssl=true;token="',
  );
  await expect(page.getByText(MOVES)).toHaveCount(0);
  await expect(page.getByText("This server's certificate is its administrator's.", { exact: false })).toBeVisible();
  await expect(page.getByRole("link", { name: ROOTS })).toHaveCount(0);
  await expect(page.getByRole("heading", { name: "Engine and limits" })).toHaveCount(0);
});

test("a registered compute out of reach: why, and its address; nothing asks the server", async ({ page }) => {
  const reg = {
    ...COMPUTES.items[0],
    backend: "registered",
    state: "unreachable",
    health_reason: "connection_refused",
    wake: null,
    endpoints: { spark_connect: "spark.corp.example:15002", flight_sql: null, port: null, tls_root: "admin" },
    endpoints_note: "not_registered",
  };
  const stubs = await open(page, "/w/acme/computes/etl-m", { [ETL]: { json: reg } });
  await expect(page.getByText("cannot reach this server: connection refused", { exact: false })).toBeVisible();
  await expect(page.getByText("registered no Flight SQL address", { exact: false })).toBeVisible();
  await expect(page.getByLabel("Code for PySpark")).toContainText("spark.corp.example:15002");
  await expect(page.getByRole("heading", { name: "Connected now" })).toHaveCount(0);
  await expect(page.getByRole("heading", { name: "Resource groups" })).toHaveCount(0);
  expect(stubs.sent.some((s) => /\/(workload|sessions)$/.test(s.path))).toBe(false);
});

test("no address for programs: the page says why and offers no code", async ({ page }) => {
  const none = {
    ...COMPUTES.items[0],
    wake: null,
    endpoints: { spark_connect: null, flight_sql: null, port: null, tls_root: "platform" },
    endpoints_note: "no_client_address",
  };
  await open(page, "/w/acme/computes/etl-m", { [ETL]: { json: none } });
  await expect(page.getByText("gives clients no address for this compute", { exact: false })).toBeVisible();
  await expect(page.getByRole("button", { name: "Copy code" })).toHaveCount(0);
  await expect(page.getByRole("link", { name: ROOTS })).toHaveCount(0);
});

test("a stopped compute: when the code is there, and nothing of a running one", async ({ page }) => {
  const stubs = await open(page, "/w/acme/computes/bi");
  await expect(page.getByText("The code to connect is here while the compute runs.")).toBeVisible();
  await expect(page.getByRole("button", { name: "Copy code" })).toHaveCount(0);
  await expect(page.getByRole("heading", { name: "Engine and limits" })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Connected now" })).toHaveCount(0);
  await expect(page.getByRole("heading", { name: "Resource groups" })).toHaveCount(0);
  expect(stubs.sent.some((s) => /\/(workload|sessions)$/.test(s.path))).toBe(false);
});

test("a stopped compute starts here; the code comes when it runs", async ({ page }) => {
  const bi = COMPUTES.items.find((c) => c.name === "bi")!;
  let state = "stopped";
  const stubs = await open(page, "/w/acme/computes/bi");
  await page.route(`**${W}/computes/bi`, (route) => route.fulfill({ json: { ...bi, state, start_refusal: null } }));
  await page.route(`**${W}/computes/bi:start`, async (route) => {
    state = "starting";
    await route.fulfill({ status: 202, json: { ...bi, state } });
  });
  const asked = page.waitForRequest((r) => r.method() === "POST" && r.url().endsWith("/computes/bi:start"));
  await page.getByRole("button", { name: "Start", exact: true }).click();
  await asked;
  await expect(page.getByRole("button", { name: "Start", exact: true })).toHaveCount(0);
  await expect(page.getByText("The code to connect is here while the compute runs.")).toBeVisible();
  // The button is gone: the focus stays in the head of the page.
  await expect(page.getByRole("button", { name: "More actions: bi" })).toBeFocused();
  await stubs.settled();
});

test("a start that the server refuses says so, and can be tried again", async ({ page }) => {
  await open(page, "/w/acme/computes/bi", {
    [`POST ${W}/computes/bi:start`]: {
      status: 409,
      json: { error: { code: "KRISHIV_QUOTA", class: "conflict", message: "No room for it now.", support_id: "4bf9" } },
    },
  });
  await page.getByRole("button", { name: "Start", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("bi did not start now");
  await expect(page.getByRole("button", { name: "Start", exact: true })).toBeEnabled();
});

test("without the right to start, a stopped compute has only the menu, at the right of the phone's bar", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(page, "/w/acme/computes/bi", {
    [`GET ${W}/computes/bi`]: { json: { ...COMPUTES.items.find((c) => c.name === "bi"), privileges: ["USE"] } },
  });
  const menu = page.getByRole("button", { name: "More actions: bi" });
  await expect(menu).toBeVisible();
  await expect(page.getByRole("button", { name: "Start", exact: true })).toHaveCount(0);
  expect((await menu.boundingBox())!.x).toBeGreaterThan(300);
});

test("a compute that failed says what it means; the server's own words are behind Details for support", async ({
  page,
}) => {
  await open(page, "/w/acme/computes/bi", {
    [`GET ${W}/computes/bi`]: {
      json: {
        ...COMPUTES.items.find((c) => c.name === "bi"),
        state: "failed",
        last_failure: { reason: "MemberFailed", message: "member m-9 exited with 137", at: "2026-11-28T17:00:00Z" },
      },
    },
  });
  const words = page.getByText("member m-9 exited with 137");
  await expect(words).toBeHidden();
  await page.getByText("Details for support", { exact: true }).click();
  await expect(words).toBeVisible();
});

test("what happened: starts and stops with their reason, no steps on the way and no guess who", async ({ page }) => {
  await open(page, "/w/acme/computes/etl-m");
  const part = page.getByRole("region", { name: "What happened" });
  const rows = part.getByRole("listitem");
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(0)).toContainText("Started");
  await expect(rows.nth(0)).toContainText("Today");
  await expect(rows.nth(1)).toContainText("Stopped after 15 minutes without a query");
  await expect(part).not.toContainText(/ by |member/);
  await expect(part.getByRole("link", { name: "Its queries" })).toHaveAttribute(
    "href",
    /\/w\/acme\/queries\?.*compute=etl-m/,
  );
});

test("a long history shows its newest ten first", async ({ page }) => {
  const items = Array.from({ length: 14 }, (_, i) => ({
    seq: 14 - i,
    reason: i % 2 === 0 ? "MemberRunning" : "Spec",
    message: "",
    actor: null,
    at: new Date(Date.parse(NOW) - (i + 1) * 3_600_000).toISOString(),
  }));
  await open(page, "/w/acme/computes/etl-m", {
    [`GET ${W}/computes/etl-m/events`]: { json: { items, next_page_token: null } },
  });
  const part = page.getByRole("region", { name: "What happened" });
  await expect(part.getByRole("listitem")).toHaveCount(10);
  await part.getByRole("button", { name: "Show more" }).click();
  await expect(part.getByRole("listitem")).toHaveCount(14);
  await expect(part.getByRole("button", { name: "Show more" })).toHaveCount(0);
});

test("delete asks for the name first", async ({ page }) => {
  const stubs = await open(page, "/w/acme/computes/bi", { [`DELETE ${W}/computes/bi`]: { status: 204 } });
  await page.getByRole("button", { name: "More actions: bi" }).click();
  await page.getByRole("menuitem", { name: "Delete" }).click();
  const dialog = page.getByRole("dialog", { name: "Delete bi?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("Programs that connect to it stop working. Your tables stay.");
  await expect(dialog.getByRole("button", { name: "Delete" })).toBeDisabled();
  await dialog.getByLabel("Type the name to confirm").fill("bi");
  await dialog.getByRole("button", { name: "Delete" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/computes$/);
  const del = stubs.sent.find((s) => s.method === "DELETE" && s.path === `${W}/computes/bi`);
  expect(del?.request.headers()["if-match"]).toBe('"4"');
});

test("a person who may only use the compute gets the code, and nothing to change or delete", async ({ page }) => {
  await open(page, "/w/acme/computes/etl-m", { [ETL]: { json: { ...COMPUTES.items[0], privileges: ["USE"] } } });
  await expect(page.getByRole("button", { name: "Copy code" })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Engine and limits" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Change", exact: true })).toHaveCount(0);
  await page.getByRole("button", { name: "More actions: etl-m" }).click();
  await expect(page.getByRole("menuitem", { name: "Copy link" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "Delete" })).toHaveCount(0);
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
  await expect(dialog).not.toContainText("Programs that connect to it stop working.");
});

test("a compute that is not shared is not found", async ({ page }) => {
  await open(page, "/w/acme/computes/secret");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Compute not found");
});

test("a window whose code does not load says so without reloading the page, and offers a reload", async ({ page }) => {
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
  const change = page.getByRole("button", { name: "Change", exact: true });
  await expect(change).toBeVisible();
  // The page's other parts have their code: only the window's own is missing.
  await page.waitForLoadState("networkidle");
  failing = true;
  await change.click();
  await expect(page.getByRole("heading", { name: "This part of the page did not load" })).toBeVisible();
  expect(refused).toBeGreaterThan(0);
  failing = false;
  await page.getByRole("main").getByRole("button", { name: "Reload" }).click();
  await change.click();
  await expect(page.getByRole("dialog", { name: "Engine and limits" })).toBeVisible();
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
    const stubs = await open(page, "/w/acme/computes/etl-m", {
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
      const stubs = await open(page, "/w/acme/computes/etl-m", { [`GET ${AT}`]: { json: compute } });
      await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
      await expect(page.getByRole("heading", { name: "Reports from this compute" })).toHaveCount(0);
      expect(stubs.sent.some((s) => s.path.endsWith("/report-tokens"))).toBe(false);
    }
  });
});
