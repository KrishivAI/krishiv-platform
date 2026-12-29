// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// "Set up with your agent" (AO1-P): Home's first-run redirect (once per sign-in, never when hidden, finished or
// without the route), the steps as the server reports them, the MCP commands from the console's own origin, the
// sample-data button (the person's click; one Idempotency-Key), the connection form's entry, and Hide / Show
// again.
import { expect, test, type Page } from "@playwright/test";
import { ONBOARDING_SERVED } from "../src/lib/onboarding-served";
import { CAPABILITIES, followLink, onboarding, stubApi, WORKSPACE } from "./stubs";

const READ_BETA = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37c/onboarding";
const READ = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding";

/** The page is the console's not-found page until the release has the guided setup (AO1). */
const pageTest = ONBOARDING_SERVED ? test : test.skip;

const steps = (page: Page) => page.getByRole("main").getByRole("listitem");

/** Opens a step by its line; one step is open at a time. */
const openStep = (page: Page, name: string) => steps(page).getByRole("button", { name, exact: true }).click();

/** "Hide this page", in the page's "…" menu. */
async function hide(page: Page) {
  await page.getByRole("button", { name: "More actions: Set up with your agent" }).click();
  await page.getByRole("menuitem", { name: "Hide this page" }).click();
}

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

test("while the release has no guided setup, Home stays Home, the user menu does not name it and the page is not found", async ({
  page,
}) => {
  test.skip(ONBOARDING_SERVED, "the guided setup is served");
  const stubs = await stubApi(page, { [READ]: { json: onboarding(2) } });
  await page.goto("/w/acme");
  await stubs.idle();
  await expect(page).toHaveURL(/\/w\/acme$/);
  await expect(page.getByRole("button", { name: "Load sample data" })).toBeVisible();
  await page.getByRole("button", { name: "Signed in as Asha Rao. Profile and sign out" }).click();
  await expect(page.getByRole("menuitem").first()).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "Set up with your agent" })).toHaveCount(0);
  await page.goto("/w/acme/onboarding");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Not found");
  await stubs.settled();
  expect(stubs.sent.filter((s) => s.path.includes("/onboarding"))).toEqual([]);
});

pageTest("a first run opens the setup page from Home, once per sign-in", async ({ page }) => {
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
  // A long line scrolls inside its box, so the keyboard must reach each box.
  for (const box of await steps(page).nth(2).locator("pre").all()) {
    await expect(box).toHaveRole("region");
    await box.focus();
    await expect(box).toBeFocused();
  }

  await page.getByRole("link", { name: "Go to Home" }).click();
  await expect(page).toHaveURL(/\/w\/acme$/);
  await stubs.idle();
  await expect(page).toHaveURL(/\/w\/acme$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(/^Good (morning|afternoon|evening), Asha$/);

  // A new tab of the same sign-in stays on Home too.
  const tab = await page.context().newPage();
  const tabStubs = await stubApi(tab, { [READ]: { json: onboarding(2) } });
  await tab.goto("/w/acme");
  await expect(tab.getByRole("heading", { level: 1 })).toHaveText(/^Good (morning|afternoon|evening), Asha$/);
  await tabStubs.idle();
  await expect(tab).toHaveURL(/\/w\/acme$/);
});

for (const [name, json] of [
  ["hidden", onboarding(2, { dismissed: true })],
  ["finished", onboarding(5)],
] as const) {
  pageTest(`Home stays Home when the setup page is ${name}`, async ({ page }) => {
    const stubs = await stubApi(page, { [READ]: { json } });
    await page.goto("/w/acme");
    await stubs.idle();
    await expect(page).toHaveURL(/\/w\/acme$/);
  });
}

pageTest("a session that ends with a 401 forgets the redirects: the next sign-in gets its own", async ({ page }) => {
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

pageTest(
  "a server without the route: Home stays Home and offers the sample data, the page says so",
  async ({ page }) => {
    const stubs = await stubApi(page, {
      [READ]: { status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "not found" } } },
    });
    await page.goto("/w/acme");
    await stubs.idle();
    await expect(page).toHaveURL(/\/w\/acme$/);
    await expect(page.getByRole("button", { name: "Load sample data" })).toBeVisible();
    await expect(page.getByRole("link", { name: "SQL editor" })).toHaveAttribute("href", "/w/acme/sql");
    await page.goto("/w/acme/onboarding");
    await expect(page.getByText("This server does not offer the guided setup.")).toBeVisible();
    await expect(page.getByRole("button", { name: "Load sample data" })).toBeVisible();
  },
);

pageTest("the MCP commands carry this install's address and no secret", async ({ page, baseURL }) => {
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
    "Cursor: merge into .cursor/mcp.json",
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

pageTest(
  "an address a shell would not read as one word gets no command, only the address and Cursor's entry",
  async ({ page, baseURL }) => {
    await stubApi(page, {
      [READ]: { json: onboarding(2) },
      "GET /api/v1/org/workspaces": { json: { items: [{ ...WORKSPACE, name: "acme(eu)" }], next_page_token: null } },
    });
    await page.goto("/w/acme(eu)/onboarding");
    const address = `${new URL(baseURL ?? "").origin}/w/acme(eu)/mcp`;
    const mcp = steps(page).nth(2);
    await expect(mcp.getByRole("code")).toHaveText(address);
    await expect(mcp.getByRole("heading", { level: 3 })).toHaveText(["Cursor: merge into .cursor/mcp.json"]);
    await expect(mcp.locator("pre")).toHaveText([JSON.stringify({ mcpServers: { krishiv: { url: address } } })]);
    await expect(mcp).toContainText("there is no command to copy");
  },
);

pageTest("Load sample data installs it with one key, then shows it loaded", async ({ page }) => {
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
  await openStep(page, "Add data");
  await page.getByRole("button", { name: "Load sample data" }).click();
  await expect(page.getByRole("status").filter({ hasText: "Sample data loaded" })).toBeVisible();
  expect(key).toMatch(/^[0-9a-f-]{36}$/);
  await expect(steps(page).nth(3)).toContainText("Done");
  await expect(page.getByRole("button", { name: "Load sample data" })).toBeHidden();
});

pageTest("the sample install shows its progress: held POST, then installing polled to installed", async ({ page }) => {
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
  await openStep(page, "Add data");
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

pageTest("a refused sample install shows the API's error and support id, and keeps Load again", async ({ page }) => {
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
  await openStep(page, "Add data");
  await page.getByRole("button", { name: "Load sample data" }).click();
  const alert = page.getByRole("alert");
  await expect(alert).toContainText("Loading the sample data failed.");
  await expect(alert).toContainText("Installing the sample needs the catalog's create right.");
  await expect(alert).toContainText("req_sample_403");
  await expect(page.getByRole("button", { name: "Load again" })).toBeVisible();
});

pageTest("one step is open at a time: the first not done, or the one the person opens", async ({ page }) => {
  await stubApi(page, { [READ]: { json: onboarding(2) } });
  await page.goto("/w/acme/onboarding");
  const line = (name: string) => steps(page).getByRole("button", { name, exact: true });
  await expect(line("Connect your agent")).toHaveAttribute("aria-expanded", "true");
  await expect(steps(page).locator("[aria-expanded=true]")).toHaveCount(1);
  // Done before anyone could open the page, with nothing left to do there: a line, not a button.
  await expect(line("Install Krishiv")).toHaveCount(0);
  await expect(line("Create the organization")).toHaveCount(0);

  await line("Add data").focus();
  await page.keyboard.press("Enter");
  await expect(line("Add data")).toHaveAttribute("aria-expanded", "true");
  await expect(steps(page).locator("[aria-expanded=true]")).toHaveCount(1);
  await expect(steps(page).nth(2).locator("pre")).toHaveCount(0);
  await page.keyboard.press("Enter");
  await expect(steps(page).locator("[aria-expanded=true]")).toHaveCount(0);
  await expect(page.getByText("Never give a password, key, token or connection string to the agent.")).toBeVisible();
});

pageTest("when the step the person is in gets done, the next one opens and has the focus", async ({ page }) => {
  await page.clock.install();
  await stubApi(page, { [READ]: { json: onboarding(2) } });
  let done = 2;
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding", (route) =>
    route.fulfill({ json: onboarding(done) }),
  );
  await page.goto("/w/acme/onboarding");
  await page.getByRole("button", { name: "Copy: Codex (the second command signs in)" }).focus();
  done = 3;
  await page.clock.runFor(31_000);
  const next = steps(page).getByRole("button", { name: "Add data", exact: true });
  await expect(next).toHaveAttribute("aria-expanded", "true");
  await expect(next).toBeFocused();
});

pageTest("with every step done no step is open, and Go to Home is the main button", async ({ page }) => {
  await stubApi(page, { [READ]: { json: onboarding(5) } });
  await page.goto("/w/acme/onboarding");
  await expect(page.getByRole("status").filter({ hasText: "Everything is set up." })).toBeVisible();
  await expect(steps(page).locator("[aria-expanded=true]")).toHaveCount(0);
  await expect(page.getByRole("main").locator(".k-btn--primary")).toHaveText(["Go to Home"]);
});

pageTest("a step done away from the page shows with no reload", async ({ page }) => {
  await page.clock.install();
  await stubApi(page, { [READ]: { json: onboarding(2) } });
  let done = 2;
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding", (route) =>
    route.fulfill({ json: onboarding(done) }),
  );
  await page.goto("/w/acme/onboarding");
  await expect(page.getByRole("status").filter({ hasText: "steps done" })).toHaveText("2 of 5 steps done");
  done = 3; // the agent connected
  await page.clock.runFor(31_000); // the page reads its topic again every 30 s
  await expect(page.getByRole("status").filter({ hasText: "steps done" })).toHaveText("3 of 5 steps done");
  await expect(steps(page).nth(2)).toContainText("Done");
});

pageTest("a failed re-read keeps the steps and says so above them", async ({ page }) => {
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

pageTest("a step this console does not know is skipped; a done step with no time reads Done", async ({ page }) => {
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

pageTest("a failed sample install says so and offers to load again", async ({ page }) => {
  await stubApi(page, { [READ]: { json: onboarding(2, { sample: "failed" }) } });
  await page.goto("/w/acme/onboarding");
  // The closed step says it on its line, the open one above its button: once either way.
  await expect(page.getByRole("alert")).toHaveText("Loading the sample data failed.");
  await openStep(page, "Add data");
  await expect(page.getByRole("alert")).toHaveText("Loading the sample data failed.");
  await expect(page.getByRole("button", { name: "Load again" })).toBeVisible();
});

pageTest("without the right to create a connection, own data says who can", async ({ page }) => {
  await stubApi(page, { [READ]: { json: onboarding(2) }, ...MAY_NOT_CONNECT });
  await page.goto("/w/acme/onboarding");
  await openStep(page, "Add data");
  await expect(page.getByText("Connecting your own data needs the right to create a connection.")).toBeVisible();
  await expect(page.getByRole("link", { name: "Connect your own data" })).toBeHidden();
});

pageTest(
  "without the right to create a catalog, the sample's button gives way to who can load it",
  async ({ page }) => {
    await stubApi(page, {
      [READ]: { json: onboarding(2) },
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
        json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, catalog: [] } },
      },
    });
    await page.goto("/w/acme/onboarding");
    await expect(page.getByText("Loading the sample data needs the right to create a catalog.")).toBeVisible();
    await expect(page.getByRole("button", { name: "Load sample data" })).toHaveCount(0);
  },
);

pageTest("in a release without connections, own data shows neither the link nor who can", async ({ page }) => {
  await stubApi(page, { [READ]: { json: onboarding(2) } });
  await page.goto("/w/acme/onboarding");
  await openStep(page, "Add data");
  await expect(page.getByRole("button", { name: "Load sample data" })).toBeVisible();
  // The menu is drawn from the same report, so the report is in.
  await expect(page.getByRole("link", { name: "Computes" })).toBeVisible();
  await expect(page.getByText("Connecting your own data needs the right to create a connection.")).toBeHidden();
  await expect(page.getByRole("link", { name: "Connect your own data" })).toBeHidden();
});

pageTest("while the capability report is not in, own data shows neither the link nor who can", async ({ page }) => {
  await stubApi(page, {
    [READ]: { json: onboarding(2) },
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
      status: 503,
      json: { error: { code: "unavailable", message: "down", support_id: "s-503" } },
    },
  });
  await page.goto("/w/acme/onboarding");
  await openStep(page, "Add data");
  await expect(page.getByRole("button", { name: "Load sample data" })).toBeVisible();
  await expect(page.getByText("Connecting your own data needs the right to create a connection.")).toBeHidden();
  await expect(page.getByRole("link", { name: "Connect your own data" })).toBeHidden();
});

pageTest("own data goes to the console's connection form", async ({ page }) => {
  await stubApi(page, { [READ]: { json: onboarding(2) }, ...CAN_CONNECT });
  await page.goto("/w/acme/onboarding");
  await openStep(page, "Add data");
  await expect(page.getByRole("link", { name: "Connect your own data" })).toHaveAttribute(
    "href",
    "/w/acme/catalog/__connect",
  );
  await openStep(page, "Run a first query");
  await expect(page.getByRole("link", { name: "Connect your own data" })).toBeHidden();
  await expect(page.getByRole("link", { name: "Or run the sample query in the SQL editor" })).toHaveAttribute(
    "href",
    "/w/acme/sql",
  );
});

pageTest("Hide this page dismisses it and goes Home; Show it again restores it", async ({ page }) => {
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
  await hide(page);
  await expect(page).toHaveURL(/\/w\/acme$/);
  expect(posted).toEqual(["POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding:dismiss"]);

  await page.getByRole("button", { name: "Signed in as Asha Rao. Profile and sign out" }).click();
  await page.getByRole("menuitem", { name: "Set up with your agent" }).click();
  await expect(page.getByText("This page is hidden from Home.")).toBeVisible();
  await page.getByRole("button", { name: "Open this page again after sign-in" }).click();
  await page.getByRole("button", { name: "More actions: Set up with your agent" }).click();
  await expect(page.getByRole("menuitem", { name: "Hide this page" })).toBeVisible();
  expect(posted).toEqual([
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding:dismiss",
    "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding:restore",
  ]);
  expect(dismissed).toBe(false);
});

pageTest("a refused Hide says so and stays on the page", async ({ page }) => {
  await stubApi(page, { [READ]: { json: onboarding(2) } });
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding:dismiss", (route) =>
    route.fulfill({ status: 403, json: { error: { code: "permission_denied", message: "not a member" } } }),
  );
  await page.goto("/w/acme/onboarding");
  await hide(page);
  await expect(page.getByRole("alert")).toContainText("not a member");
  await expect(page).toHaveURL(/\/w\/acme\/onboarding$/);
  await expect(page.getByRole("button", { name: "More actions: Set up with your agent" })).toBeEnabled();
});

pageTest("Hide holds on Home even when the re-read after it fails", async ({ page }) => {
  await stubApi(page, { [READ]: { json: onboarding(2) } });
  let dismissed = false;
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding:dismiss", async (route) => {
    dismissed = true;
    await route.fulfill({ status: 204 });
  });
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding", (route) =>
    dismissed
      ? route.fulfill({ status: 503, json: { error: { code: "UNAVAILABLE", message: "try later" } } })
      : route.fulfill({ json: onboarding(2) }),
  );
  // Opened directly, so Home's one redirect is still unused.
  await page.goto("/w/acme/onboarding");
  await hide(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(/^Good (morning|afternoon|evening), Asha$/, {
    timeout: 20_000,
  });
  await expect(page).toHaveURL(/\/w\/acme$/);
});

pageTest("each workspace opens its own setup page once, also after a switch of workspace on Home", async ({ page }) => {
  const stubs = await stubApi(page, {
    [READ]: { json: onboarding(2) },
    [READ_BETA]: { json: { ...onboarding(2), workspace_id: "ws_01jde6x3rgf8xsrbaebxn7q37c" } },
  });
  await page.goto("/w/acme");
  await expect(page).toHaveURL(/\/w\/acme\/onboarding$/);
  await page.getByRole("link", { name: "Go to Home" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(/^Good (morning|afternoon|evening), Asha$/);
  // acme's opening is spent, beta's is not.
  await followLink(page, "/w/beta");
  await expect(page).toHaveURL(/\/w\/beta\/onboarding$/);
  await followLink(page, "/w/acme");
  await expect(page).toHaveURL(/\/w\/acme$/);
  await stubs.idle();
  await expect(page).toHaveURL(/\/w\/acme$/);
});
