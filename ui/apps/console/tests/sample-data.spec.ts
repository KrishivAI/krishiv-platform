// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Home's sample data (J6): the button installs it (the person's click; one Idempotency-Key), the page follows the
// operation, and a refused, failed or unreadable install says which it was and can be started again.
import { expect, test, type Page } from "@playwright/test";
import { CAPABILITIES, CATALOGS, HOME, stubApi, WORKSPACE } from "./stubs";

test("Home offers the sample data and the SQL editor", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.goto("/w/acme");
  await stubs.idle();
  await expect(page).toHaveURL(/\/w\/acme$/);
  await expect(page.getByRole("button", { name: "Load sample data" })).toBeVisible();
  await expect(page.getByRole("link", { name: "SQL editor" })).toHaveAttribute("href", "/w/acme/sql");
});

const LOADED = {
  items: [
    CATALOGS.items[0],
    { id: "cat_sample", name: "samples", kind: "managed", owner: "usr_asha", created_at: "2026-11-02", version: 1 },
  ],
};
const API = `/api/v1/w/${WORKSPACE.id}`;
/** Home with a first step still open: the panel with the steps goes when every one is done. */
const STARTING = {
  json: {
    ...HOME,
    first_steps: { ...HOME.first_steps, steps: HOME.first_steps.steps.map((s) => ({ ...s, at: null })) },
  },
};

test("sample data loaded before is a step that is done, without the button", async ({ page }) => {
  const found = { items: [{ id: "tbl_lineitem", kind: "table", full_name: "samples.tpch.lineitem" }] };
  const stubs = await stubApi(page, {
    [`GET ${API}/catalogs`]: { json: LOADED },
    [`GET ${API}/lookup`]: { json: found },
    [`GET ${API}/home`]: STARTING,
  });
  await page.goto("/w/acme");
  await expect(page.getByRole("heading", { name: "Try the sample data Done", exact: true })).toBeVisible();
  await stubs.idle();
  await expect(page.getByRole("button", { name: /Load sample data|Load again/ })).toHaveCount(0);
  const asked = stubs.sent.filter((s) => s.path === `${API}/lookup`);
  expect(asked.map((s) => new URL(s.request.url()).searchParams.get("name"))).toEqual(["samples.tpch.lineitem"]);
});

const MAY_NOT_LOAD = {
  [`GET ${API}/me/capabilities`]: { json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, catalog: [] } } },
};

test("without the right to create a catalog Home says who can load the sample, with no button", async ({ page }) => {
  const stubs = await stubApi(page, MAY_NOT_LOAD);
  await page.goto("/w/acme");
  await expect(page.getByText("Loading the sample data needs the right to create a catalog.")).toBeVisible();
  await stubs.idle();
  await expect(page.getByRole("button", { name: "Load sample data" })).toHaveCount(0);
});

test("sample data loaded before is a done step for a person who could not load it", async ({ page }) => {
  await stubApi(page, {
    ...MAY_NOT_LOAD,
    [`GET ${API}/catalogs`]: { json: LOADED },
    [`GET ${API}/lookup`]: {
      json: { items: [{ id: "tbl_lineitem", kind: "table", full_name: "samples.tpch.lineitem" }] },
    },
    [`GET ${API}/home`]: STARTING,
  });
  await page.goto("/w/acme");
  await expect(page.getByRole("heading", { name: "Try the sample data Done", exact: true })).toBeVisible();
  await expect(page.getByText("Loading the sample data needs the right")).toHaveCount(0);
});

test("a samples catalog without the sample's tables still has the offer", async ({ page }) => {
  await stubApi(page, {
    [`GET ${API}/catalogs`]: { json: LOADED },
    [`GET ${API}/lookup`]: { status: 404, json: { error: { code: "not_found", message: "x", support_id: "s" } } },
  });
  await page.goto("/w/acme");
  await expect(page.getByRole("button", { name: "Load sample data" })).toBeVisible();
  await expect(page.getByRole("alert")).toHaveCount(0);
});

test("without a samples catalog of its own the workspace is offered it, and no name is looked up", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.goto("/w/acme");
  await expect(page.getByRole("button", { name: "Load sample data" })).toBeVisible();
  await stubs.idle();
  expect(stubs.sent.filter((s) => s.path === `${API}/lookup`)).toHaveLength(0);
});

/** Home, whose sample install answers `post` and its operation `states` in turn; a `null` state is a refused read. */
async function sampleOnly(
  page: Page,
  post: { status: number; json: unknown },
  states: (object | null)[] = [],
  held: Promise<void> = Promise.resolve(),
) {
  const stubs = await stubApi(page, {
    [`POST /api/v1/w/${WORKSPACE.id}/samples:install`]: post,
    [`GET ${API}/home`]: STARTING,
  });
  let reads = 0;
  await page.route(`**/api/v1/w/${WORKSPACE.id}/operations/op_1`, async (route) => {
    const state = states[Math.min(reads++, states.length - 1)];
    // A finished state waits for `held`: the test sees the running install first, however slowly it runs.
    if (state && "state" in state && state.state !== "running") await held;
    const json = state ?? { error: { code: "not_found", message: "not found" } };
    return route.fulfill({ status: state ? 200 : 404, json });
  });
  await page.goto("/w/acme");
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

test("the button loads the sample data once and follows its operation", async ({ page }) => {
  let release = () => {};
  const held = new Promise<void>((resolve) => (release = resolve));
  const states = [op("running"), op("succeeded")];
  const stubs = await sampleOnly(page, { status: 202, json: op("running") }, states, held);
  await expect(page.getByRole("status").filter({ hasText: "Loading the sample data" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Load sample data" })).toBeHidden();
  release();
  await expect(page.getByRole("status").filter({ hasText: "Sample data loaded" })).toBeVisible({ timeout: 10_000 });
  const query = page.getByRole("region", { name: "Run the sample query in the SQL editor:" });
  await expect(query).toContainText("FROM samples.tpch.lineitem");
  await query.focus();
  await expect(query).toBeFocused();
  await expect(page.getByRole("link", { name: "SQL editor" })).toHaveAttribute("href", "/w/acme/sql");
  const posts = stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith("/samples:install"));
  expect(posts).toHaveLength(1);
  expect(posts[0]?.request.headers()["idempotency-key"]).toMatch(/^[0-9a-f-]{36}$/);
});

test("Home opened again after an install has the step done, without the button in between", async ({ page }) => {
  await sampleOnly(page, { status: 202, json: op("running") }, [op("succeeded")]);
  await expect(page.getByRole("status").filter({ hasText: "Sample data loaded" })).toBeVisible();
  await page.getByRole("main").getByRole("link", { name: "SQL editor" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/sql/);
  // The new visit's own look at the catalog gets no answer: what is shown comes from the install.
  await page.route(`**${API}/catalogs?*`, () => {});
  await page.goBack();
  await expect(page.getByRole("heading", { name: "Try the sample data Done", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "Load sample data" })).toHaveCount(0);
});

test("sample data that is there already is not an error", async ({ page }) => {
  const json = { error: { code: "conflict", message: "The sample data is already installed.", support_id: "s-1" } };
  await sampleOnly(page, { status: 409, json });
  await expect(page.getByRole("status").filter({ hasText: "already loaded" })).toBeVisible();
  await expect(page.getByRole("alert")).toHaveCount(0);
});

test("a failed install says why and can be started again", async ({ page }) => {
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

test("an install whose operation cannot be read is not called failed", async ({ page }) => {
  await sampleOnly(page, { status: 202, json: op("running") }, [null, op("succeeded")]);
  await expect(page.getByRole("alert")).toContainText("Could not read how the loading goes");
  await expect(page.getByRole("main")).not.toContainText("Loading the sample data failed");
  // The running install answers with the same operation, which is read again.
  await page.getByRole("button", { name: "Load again" }).click();
  await expect(page.getByRole("status").filter({ hasText: "Sample data loaded" })).toBeVisible();
});

test("an install that ended in a state not known here is neither running nor failed", async ({ page }) => {
  const over = { ...op("superseded"), finished_at: "2026-12-02T10:01:00Z" };
  await sampleOnly(page, { status: 202, json: op("running") }, [over]);
  await expect(page.getByRole("alert")).toContainText("The loading ended, but it is not known");
  await expect(page.getByRole("main")).not.toContainText("It may still be running");
  await expect(page.getByRole("main")).not.toContainText("Loading the sample data failed");
  await expect(page.getByRole("button", { name: "Load again" })).toBeVisible();
});

test("a refused sample install shows the API's error and support id, and keeps Load again", async ({ page }) => {
  await stubApi(page);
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
  await page.goto("/w/acme");
  await page.getByRole("button", { name: "Load sample data" }).click();
  const alert = page.getByRole("alert");
  await expect(alert).toContainText("Loading the sample data failed.");
  await expect(alert).toContainText("Installing the sample needs the catalog's create right.");
  await expect(alert).toContainText("req_sample_403");
  await expect(page.getByRole("button", { name: "Load again" })).toBeVisible();
});
