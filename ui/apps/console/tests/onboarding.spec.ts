// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// "Set up with your agent" (AO1-7): Home's first-run redirect (once per tab, never when hidden, finished or
// without the route), the steps as the server reports them, the MCP commands from the console's own origin, the
// sample-data button (the person's click; one Idempotency-Key), the connection form's entry, and Hide / Show
// again.
import { expect, test, type Page } from "@playwright/test";
import { CAPABILITIES, onboarding, stubApi, WORKSPACE } from "./stubs";

const READ = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding";

const steps = (page: Page) => page.getByRole("main").getByRole("listitem");

/** A capability report that may create a connection (the connection form's entry shows then). */
const CAN_CONNECT = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
    json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, connection: ["CREATE"] } },
  },
};

/** A report that may not create one, in a release that has connections. */
const MAY_NOT_CONNECT = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
    json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, connection: [] } },
  },
};

/** An event of TA4.10 as one server-sent message. */
const sse = (event: unknown) => `id: 1\ndata: ${JSON.stringify(event)}\n\n`;

test("a first run opens the setup page from Home, once per tab", async ({ page }) => {
  const stubs = await stubApi(page, { [READ]: { json: onboarding(2) } });
  await page.goto("/w/acme");
  await expect(page).toHaveURL(/\/w\/acme\/onboarding$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Set up with your agent");
  await expect(page.getByRole("status").filter({ hasText: "steps done" })).toHaveText("2 of 5 steps done");
  await expect(steps(page).getByRole("heading", { level: 2 })).toHaveText([
    "Install Krishiv",
    "Create the organization",
    "Connect your agent",
    "Add data",
    "Run a first query",
  ]);
  await expect(steps(page).nth(2)).toHaveAttribute("aria-current", "step");
  await expect(steps(page).nth(0)).toContainText("Done");
  await expect(steps(page).nth(3)).toContainText("Not done yet");

  await page.getByRole("link", { name: "Go to Home" }).click();
  await expect(page).toHaveURL(/\/w\/acme$/);
  await stubs.idle();
  await expect(page).toHaveURL(/\/w\/acme$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Home");
});

for (const [name, json] of [
  ["hidden", onboarding(2, { dismissed: true })],
  ["finished", onboarding(5)],
] as const) {
  test(`Home stays Home when the setup page is ${name}`, async ({ page }) => {
    const stubs = await stubApi(page, { [READ]: { json } });
    await page.goto("/w/acme");
    await stubs.idle();
    await expect(page).toHaveURL(/\/w\/acme$/);
  });
}

test("a session that ends with a 401 forgets the tab's redirects: the next sign-in gets its own", async ({ page }) => {
  await stubApi(page, { [READ]: { json: onboarding(2) } });
  await page.goto("/w/acme");
  await expect(page).toHaveURL(/\/w\/acme\/onboarding$/);
  await page.getByRole("link", { name: "Go to Home" }).click();
  await expect(page).toHaveURL(/\/w\/acme$/);

  await page.route(
    "**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities",
    (route) =>
      route.fulfill({
        status: 401,
        json: { error: { code: "unauthenticated", message: "signed out", support_id: "s-401" } },
      }),
    { times: 1 },
  );
  await page.reload();
  await expect(page).toHaveURL(/\/login\?next=/);

  await page.goto("/w/acme");
  await expect(page).toHaveURL(/\/w\/acme\/onboarding$/);
});

test("a server without the route: Home stays Home and offers the sample data, the page says so", async ({ page }) => {
  const stubs = await stubApi(page, {
    [READ]: { status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "not found" } } },
  });
  await page.goto("/w/acme");
  await stubs.idle();
  await expect(page).toHaveURL(/\/w\/acme$/);
  // The console's way to the sample data on 0.1 (rc.1 audit P1: J6 needed a hand-made API call).
  await expect(page.getByRole("button", { name: "Load sample data" })).toBeVisible();
  await expect(page.getByRole("link", { name: "SQL editor" })).toHaveAttribute("href", "/w/acme/sql");
  await page.goto("/w/acme/onboarding");
  await expect(page.getByText("This server does not offer the guided setup.")).toBeVisible();
});

/**
 * A server without the onboarding route, whose sample install answers `post` and its operation `states` in turn; a
 * `null` state is a read that is refused.
 */
async function sampleOnly(page: Page, post: { status: number; json: unknown }, states: (object | null)[] = []) {
  const stubs = await stubApi(page, {
    [READ]: { status: 404, json: { error: { code: "not_found", message: "not found" } } },
    [`POST /api/v1/w/${WORKSPACE.id}/samples:install`]: post,
  });
  let reads = 0;
  await page.route(`**/api/v1/w/${WORKSPACE.id}/operations/op_1`, (route) => {
    const state = states[Math.min(reads++, states.length - 1)];
    const json = state ?? { error: { code: "not_found", message: "not found" } };
    return route.fulfill({ status: state ? 200 : 404, json });
  });
  await page.goto("/w/acme/onboarding");
  await page.getByRole("button", { name: "Load sample data" }).click();
  return stubs;
}

const op = (state: string, error?: object) => ({
  id: "op_1",
  kind: "sample.install",
  state,
  target: { type: "workspace", id: WORKSPACE.id },
  created_at: "2026-12-02T10:00:00Z",
  ...(error ? { error } : {}),
});

test("a server without the route still loads the sample data and follows its operation", async ({ page }) => {
  const stubs = await sampleOnly(page, { status: 202, json: op("running") }, [op("running"), op("succeeded")]);
  await expect(page.getByRole("status").filter({ hasText: "Loading the sample data" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Load sample data" })).toBeHidden();
  await expect(page.getByRole("status").filter({ hasText: "Sample data loaded" })).toBeVisible({ timeout: 10_000 });
  await expect(page.getByRole("main")).toContainText("FROM samples.tpch.lineitem");
  await expect(page.getByRole("link", { name: "SQL editor" })).toHaveAttribute("href", "/w/acme/sql");
  const posts = stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith("/samples:install"));
  expect(posts).toHaveLength(1);
  expect(posts[0]?.request.headers()["idempotency-key"]).toMatch(/^[0-9a-f-]{36}$/);
});

test("without the route: sample data that is there already is not an error", async ({ page }) => {
  const json = { error: { code: "conflict", message: "The sample data is already installed.", support_id: "s-1" } };
  await sampleOnly(page, { status: 409, json });
  await expect(page.getByRole("status").filter({ hasText: "already loaded" })).toBeVisible();
  await expect(page.getByRole("alert")).toHaveCount(0);
});

test("without the route: a failed install says why and can be started again", async ({ page }) => {
  const error = {
    code: "conflict",
    class: "KRISHIV_SAMPLE_NAME_TAKEN",
    message: "The catalog `samples` holds a table of yours.",
    support_id: "s-2",
  };
  await sampleOnly(page, { status: 202, json: op("running") }, [op("failed", error)]);
  await expect(page.getByRole("alert")).toContainText("holds a table of yours");
  await expect(page.getByRole("button", { name: "Load again" })).toBeVisible();
});

test("without the route: an install whose operation cannot be read is not called failed", async ({ page }) => {
  await sampleOnly(page, { status: 202, json: op("running") }, [null, op("succeeded")]);
  await expect(page.getByRole("alert")).toContainText("Could not read how the loading goes");
  await expect(page.getByRole("main")).not.toContainText("Loading the sample data failed");
  // The running install answers with the same operation, which is read again.
  await page.getByRole("button", { name: "Load again" }).click();
  await expect(page.getByRole("status").filter({ hasText: "Sample data loaded" })).toBeVisible();
});

test("the MCP commands carry this install's address and no secret", async ({ page, baseURL }) => {
  // Fields the page must not show: a step's record (`from`, for people reading the API) and the operation id.
  const base = onboarding(2, { sample: "installing" });
  const json = {
    ...base,
    steps: base.steps.map((st) => ({ ...st, from: `record-of-${st.step}` })),
    sample: { state: "installing", operation: "op_secretish_42" },
  };
  await stubApi(page, { [READ]: { json } });
  await page.goto("/w/acme/onboarding");
  const address = `${new URL(baseURL ?? "").origin}/w/acme/mcp`;
  const mcp = steps(page).nth(2);
  await expect(mcp.getByRole("code")).toHaveText(address);
  await expect(mcp.getByRole("heading", { level: 3 })).toHaveText([
    "Claude Code",
    "Codex (the second command signs in)",
    "Cursor: add to .cursor/mcp.json",
  ]);
  await expect(mcp.locator("pre")).toHaveText([
    `claude mcp add --transport http krishiv ${address}`,
    `codex mcp add krishiv --url ${address}\ncodex mcp login krishiv`,
    JSON.stringify({ mcpServers: { krishiv: { url: address } } }),
  ]);
  await expect(mcp.getByRole("button", { name: "Copy: Claude Code" })).toBeVisible();
  const main = page.getByRole("main");
  // The text the person copies (commands, address, prompt) carries no credential of any form.
  for (const copied of await main.locator("pre, code").allInnerTexts()) {
    expect(copied).not.toMatch(/token|password|secret|bearer|basic |api[_-]?key|:\/\/[^/\s]*@/i);
  }
  await expect(main).not.toContainText("record-of-");
  await expect(main).not.toContainText("op_secretish_42");
  await expect(main).not.toContainText(/:\/\/[^/\s]*@/); // no user:pass@ anywhere
});

test("Load sample data installs it with one key, then shows it loaded", async ({ page }) => {
  await stubApi(page, { [READ]: { json: onboarding(2) } });
  let installed = false;
  let key: string | null = null;
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/samples:install", async (route) => {
    key = await route.request().headerValue("Idempotency-Key");
    installed = true;
    await route.fulfill({
      status: 202,
      json: { id: "op_1", kind: "sample.install", state: "running", created_at: "2026-12-02T10:00:00Z" },
    });
  });
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding", (route) =>
    route.fulfill({ json: installed ? onboarding(4, { sample: "installed" }) : onboarding(2) }),
  );
  await page.goto("/w/acme/onboarding");
  await page.getByRole("button", { name: "Load sample data" }).click();
  await expect(page.getByRole("status").filter({ hasText: "Sample data loaded" })).toBeVisible();
  expect(key).toMatch(/^[0-9a-f-]{36}$/);
  await expect(steps(page).nth(3)).toContainText("Done");
  await expect(page.getByRole("button", { name: "Load sample data" })).toBeHidden();
});

test("the sample install shows its progress: held POST, then installing polled to installed", async ({ page }) => {
  await stubApi(page, { [READ]: { json: onboarding(2) } });
  let release: () => void = () => undefined;
  const held = new Promise<void>((r) => (release = r));
  let posts = 0;
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/samples:install", async (route) => {
    posts++;
    await held;
    await route.fulfill({
      status: 202,
      json: { id: "op_1", kind: "sample.install", state: "running", created_at: "2026-12-02T10:00:00Z" },
    });
  });
  let reads = 0;
  let afterPost = 0;
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding", (route) => {
    reads++;
    if (posts === 0) return route.fulfill({ json: onboarding(2) });
    afterPost++;
    return route.fulfill({
      json: afterPost <= 2 ? onboarding(2, { sample: "installing" }) : onboarding(4, { sample: "installed" }),
    });
  });
  await page.goto("/w/acme/onboarding");
  await page.getByRole("button", { name: "Load sample data" }).click();
  // (a) While the POST is open: the status shows, the button is gone (no second click).
  await expect(page.getByRole("status").filter({ hasText: "Loading the sample data" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Load sample data" })).toBeHidden();
  const readsBefore = reads;
  release();
  // (b) The server says installing twice, then installed: the 2 s poll reaches it with no reload, no second POST.
  await expect(page.getByRole("status").filter({ hasText: "Sample data loaded" })).toBeVisible({ timeout: 10_000 });
  expect(afterPost).toBeGreaterThanOrEqual(3);
  expect(reads - readsBefore).toBeGreaterThanOrEqual(3);
  expect(posts).toBe(1);
  await expect(steps(page).nth(3)).toContainText("Done");
});

test("a refused sample install shows the API's error and support id, and keeps Load again", async ({ page }) => {
  await stubApi(page, { [READ]: { json: onboarding(2) } });
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/samples:install", (route) =>
    route.fulfill({
      status: 403,
      headers: { "X-Request-Id": "req_sample_403" },
      json: {
        error: {
          code: "permission_denied",
          message: "Installing the sample needs the catalog's create right.",
          support_id: "req_sample_403",
        },
      },
    }),
  );
  await page.goto("/w/acme/onboarding");
  await page.getByRole("button", { name: "Load sample data" }).click();
  const alert = page.getByRole("alert");
  await expect(alert).toContainText("Loading the sample data failed.");
  await expect(alert).toContainText("Installing the sample needs the catalog's create right.");
  await expect(alert).toContainText("req_sample_403");
  await expect(page.getByRole("button", { name: "Load again" })).toBeVisible();
});

test("an onboarding.changed event on the stream moves the page with no reload", async ({ page }) => {
  await stubApi(page, { [READ]: { json: onboarding(2) } });
  let done = 2;
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding", (route) =>
    route.fulfill({ json: onboarding(done) }),
  );
  let send: () => void = () => undefined;
  const sent = new Promise<void>((r) => (send = r));
  let topics: string | null = null;
  let first = true;
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/events*", async (route) => {
    topics = new URL(route.request().url()).searchParams.get("topics");
    if (!first) return; // a reconnect stays open and quiet
    first = false;
    await sent;
    await route.fulfill({
      status: 200,
      headers: { "Content-Type": "text/event-stream" },
      body: sse({
        id: "e-1",
        type: "onboarding.changed",
        subject: { type: "onboarding", id: "m-1" },
        workspace_id: "ws_01jde6x3rgf8xsrbaebxn7q37a",
        data: onboarding(3),
      }),
    });
  });
  await page.goto("/w/acme/onboarding");
  await expect(page.getByRole("status").filter({ hasText: "steps done" })).toHaveText("2 of 5 steps done");
  await expect.poll(() => topics).toContain("onboarding.changed");
  done = 3; // the agent connected, away from this page
  send();
  await expect(page.getByRole("status").filter({ hasText: "steps done" })).toHaveText("3 of 5 steps done");
  await expect(steps(page).nth(2)).toContainText("Done");
});

test("a failed re-read keeps the steps and says so above them", async ({ page }) => {
  await stubApi(page, { [READ]: { json: onboarding(2) } });
  let fail = false;
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding", (route) =>
    fail
      ? route.fulfill({ status: 503, json: { error: { code: "UNAVAILABLE", message: "try later" } } })
      : route.fulfill({ json: onboarding(2, { sample: "installing" }) }),
  );
  await page.goto("/w/acme/onboarding");
  await expect(page.getByRole("status").filter({ hasText: "steps done" })).toHaveText("2 of 5 steps done");
  fail = true; // the next 2 s poll fails
  await expect(page.getByRole("alert")).toContainText("try later", { timeout: 10_000 });
  await expect(steps(page)).toHaveCount(5);
});

test("a step this console does not know is skipped; a done step with no time reads Done", async ({ page }) => {
  const base = onboarding(1);
  const json = {
    ...base,
    steps: [{ ...base.steps[0], at: null }, ...base.steps.slice(1), { step: "future_step", done: false, at: null }],
  };
  await stubApi(page, { [READ]: { json } });
  await page.goto("/w/acme/onboarding");
  await expect(steps(page)).toHaveCount(5);
  await expect(page.getByRole("status").filter({ hasText: "steps done" })).toHaveText("1 of 5 steps done");
  await expect(steps(page).nth(0).locator(".k-badge")).toHaveText("Done");
});

test("a failed sample install says so and offers to load again", async ({ page }) => {
  await stubApi(page, { [READ]: { json: onboarding(2, { sample: "failed" }) } });
  await page.goto("/w/acme/onboarding");
  await expect(page.getByRole("alert")).toHaveText("Loading the sample data failed.");
  await expect(page.getByRole("button", { name: "Load again" })).toBeVisible();
});

test("without the right to create a connection, own data says who can", async ({ page }) => {
  await stubApi(page, { [READ]: { json: onboarding(2) }, ...MAY_NOT_CONNECT });
  await page.goto("/w/acme/onboarding");
  await expect(page.getByText("Connecting your own data needs the right to create a connection.")).toBeVisible();
  await expect(page.getByRole("link", { name: "Connect your own data" })).toBeHidden();
});

test("in a release without connections, own data shows neither the link nor who can", async ({ page }) => {
  await stubApi(page, { [READ]: { json: onboarding(2) } });
  await page.goto("/w/acme/onboarding");
  await expect(page.getByRole("button", { name: "Load sample data" })).toBeVisible();
  // The menu is drawn from the same report, so the report is in.
  await expect(page.getByRole("link", { name: "Computes" })).toBeVisible();
  await expect(page.getByText("Connecting your own data needs the right to create a connection.")).toBeHidden();
  await expect(page.getByRole("link", { name: "Connect your own data" })).toBeHidden();
});

test("while the capability report is not in, own data shows neither the link nor who can", async ({ page }) => {
  await stubApi(page, {
    [READ]: { json: onboarding(2) },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
      status: 503,
      json: { error: { code: "unavailable", message: "down", support_id: "s-503" } },
    },
  });
  await page.goto("/w/acme/onboarding");
  await expect(page.getByRole("button", { name: "Load sample data" })).toBeVisible();
  await expect(page.getByText("Connecting your own data needs the right to create a connection.")).toBeHidden();
  await expect(page.getByRole("link", { name: "Connect your own data" })).toBeHidden();
});

test("own data goes to the console's connection form", async ({ page }) => {
  await stubApi(page, { [READ]: { json: onboarding(2) }, ...CAN_CONNECT });
  await page.goto("/w/acme/onboarding");
  await expect(page.getByRole("link", { name: "Connect your own data" })).toHaveAttribute(
    "href",
    "/w/acme/catalog?new=connection",
  );
  await expect(page.getByRole("link", { name: "Or run the sample query in the SQL editor" })).toHaveAttribute(
    "href",
    "/w/acme/sql",
  );
});

test("Hide this page dismisses it and goes Home; Show it again restores it", async ({ page }) => {
  await stubApi(page, { [READ]: { json: onboarding(2) } });
  let dismissed = false;
  const posted: string[] = [];
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding:*", async (route) => {
    posted.push(`${route.request().method()} ${new URL(route.request().url()).pathname}`);
    dismissed = route.request().url().endsWith(":dismiss");
    await route.fulfill({ status: 204 });
  });
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding", (route) =>
    route.fulfill({ json: onboarding(2, { dismissed }) }),
  );
  await page.goto("/w/acme/onboarding");
  await page.getByRole("button", { name: "Hide this page" }).click();
  await expect(page).toHaveURL(/\/w\/acme$/);
  expect(posted).toEqual(["POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding:dismiss"]);

  await page.getByRole("button", { name: "Help" }).click();
  await page.getByRole("menuitem", { name: "Set up with your agent" }).click();
  await expect(page.getByText("This page is hidden from Home.")).toBeVisible();
  await page.getByRole("button", { name: "Show it again on first visits" }).click();
  await expect(page.getByRole("button", { name: "Hide this page" })).toBeVisible();
  expect(posted).toEqual([
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding:dismiss",
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding:restore",
  ]);
  expect(dismissed).toBe(false);
});
