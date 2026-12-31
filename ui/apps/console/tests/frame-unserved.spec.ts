// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The frame when the server does not serve a read, does not answer, or is out of reach.
import { expect, test } from "@playwright/test";
import { refuseNewChunks } from "./chunks";
import { stubApi, WORKSPACE, WS_MEMBERS } from "./stubs";

// A server that does not serve the capability report or a page's read (it answers 404): the workspace list decides
// whether the workspace exists, and a read it does not serve says "Not available yet", never "Not found".
const NOT_SERVED = { status: 404, json: { error: { code: "KRISHIV_NOT_FOUND", message: "not found" } } };

test("a listed workspace whose capability read answers 404 shows the frame with the whole menu", async ({ page }) => {
  await stubApi(page, { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": NOT_SERVED });
  await page.goto("/w/acme");
  const nav = page.getByRole("navigation", { name: "Workspace" });
  await expect(nav.getByRole("link", { name: "Activity" })).toBeVisible({ timeout: 15_000 });
  await expect(nav.getByRole("link", { name: "Settings" })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Not found" })).toHaveCount(0);
});

test("a workspace the list does not name is still Not found when its capability read answers 404", async ({ page }) => {
  await stubApi(page, { "GET /api/v1/w/ghost/me/capabilities": NOT_SERVED });
  await page.goto("/w/ghost");
  await expect(page.getByRole("heading", { name: "Not found" })).toBeVisible({ timeout: 15_000 });
});

test("a page read the server does not serve says it is not available yet, with a way back", async ({ page }) => {
  await stubApi(page, {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": NOT_SERVED,
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/members": NOT_SERVED,
  });
  await page.goto("/w/acme/access");
  await expect(page.getByText("Not available yet", { exact: true }).first()).toBeVisible({ timeout: 15_000 });
  await expect(page.getByRole("heading", { name: "Not found" })).toHaveCount(0);
  const state = page.getByRole("alert").filter({ hasText: "Not available yet" }).first();
  await expect(state.getByRole("button", { name: "Try again" })).toHaveCount(0);
  await expect(state.getByRole("link", { name: "Go to the start page" })).toBeVisible();
});

test("a page opened with no connection says so, inside the console", async ({ page, context }) => {
  const stubs = await stubApi(page);
  const chunks = await refuseNewChunks(page);
  await page.goto("/w/acme");
  await stubs.settled();
  chunks.failing = true;
  await context.setOffline(true);
  await page.getByRole("navigation", { name: "Workspace" }).getByRole("link", { name: "Activity" }).click();
  await expect(page.getByRole("heading", { level: 1, name: "Something went wrong" })).toBeVisible();
  await expect(page.getByText("You are offline. Check your connection, then reload this page.")).toBeVisible();
  await expect(page.getByRole("link", { name: "Go to the start page" })).toBeVisible();
});

test("a read that got no answer says to check the connection; a long wait is in minutes", async ({ page }) => {
  await stubApi(page);
  await page.route(/\/api\/v1\/org\/teams/, (route) => route.abort());
  await page.goto("/org/teams");
  const state = page.getByRole("alert").filter({ hasText: "Something went wrong" });
  await expect(state).toContainText("This could not load. Check your connection, then try again.", { timeout: 30_000 });
  await expect(state.getByRole("button", { name: "Try again" })).toBeVisible();
  await page.route(/\/api\/v1\/org\/people/, (route) =>
    route.fulfill({
      status: 429,
      headers: { "Retry-After": "600" },
      json: { error: { code: "rate_limited", class: "KRISHIV_RATE_LIMITED", message: "Too many requests." } },
    }),
  );
  await page.goto("/org/people");
  const limited = page.getByRole("alert").filter({ hasText: "Too many requests" });
  await expect(limited).toContainText("Try again in 10 minutes.", { timeout: 30_000 });
  await expect(limited).not.toContainText("KRISHIV_RATE_LIMITED");
});

test("organization and /me reads the server does not serve say not available yet (rc.1 audit)", async ({ page }) => {
  await stubApi(page, {
    "GET /api/v1/org/people": NOT_SERVED,
    "GET /api/v1/org/teams": NOT_SERVED,
    "GET /api/v1/org/service-principals": NOT_SERVED,
    "GET /api/v1/org/agents": NOT_SERVED,
    "GET /api/v1/org/workspaces": NOT_SERVED,
    "GET /api/v1/org/flags": NOT_SERVED,
    "GET /api/v1/org/audit": NOT_SERVED,
    "GET /api/v1/org/system/health": NOT_SERVED,
    "GET /api/v1/org/quotas": NOT_SERVED,
    "GET /api/v1/org/system/backup-schedule": NOT_SERVED,
    "GET /api/v1/org/system/backups": NOT_SERVED,
    "GET /api/v1/org": NOT_SERVED,
    "GET /api/v1/me/credentials": NOT_SERVED,
    "GET /api/v1/me/sessions": NOT_SERVED,
  });
  await page.route(/\/api\/v1\/org\/settings\//, (route) => route.fulfill(NOT_SERVED));
  for (const path of [
    "/org/people",
    "/org/teams",
    "/org/service-principals",
    "/org/agents",
    "/org/sign-in",
    "/org/workspaces",
    "/org/settings",
    "/org/quotas",
    "/org/flags",
    "/org/audit",
    "/org/system",
    "/org/system/backups",
    "/me",
  ]) {
    await page.goto(path);
    await expect(page.getByText("Not available yet", { exact: true }).first(), path).toBeVisible({ timeout: 15_000 });
    await expect(page.getByText("Something went wrong"), path).toHaveCount(0);
  }
});

test("no page asks for an events stream, and none says it is reconnecting", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.goto("/w/acme/computes");
  await stubs.settled();
  expect(stubs.sent.filter((s) => s.path.endsWith("/events"))).toEqual([]);
  await expect(page.getByText(/Reconnecting/)).toHaveCount(0);
});

test("an action that answers 404 keeps its own words, not the not-available-yet text", async ({ page }) => {
  await stubApi(page, {
    [`PUT /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/role-bindings/${WS_MEMBERS.items.find((x) => x.name === "data-eng")?.id}`]:
      NOT_SERVED,
  });
  await page.goto("/w/acme/access?tab=groups");
  await page.getByRole("combobox", { name: "Role of data-eng" }).selectOption("viewer", { timeout: 15_000 });
  await expect(page.getByText(/The role of data-eng was not changed/)).toBeVisible();
  await expect(page.getByText("Not available yet", { exact: true })).toHaveCount(0);
});

test("Access, Settings and Queries render and ask the server for themselves when the capability read answers 404", async ({
  page,
}) => {
  const report = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities";
  const stubs = await stubApi(page, { [`GET ${report}`]: NOT_SERVED });
  for (const [path, menu, entry] of [
    ["access", "Settings", "Access"],
    ["settings", "Settings", "General"],
    ["queries", "Workspace", "Home"],
  ] as const) {
    const before = stubs.sent.length;
    await page.goto(`/w/acme/${path}`);
    await expect(page.getByRole("navigation", { name: menu }).getByRole("link", { name: entry })).toBeVisible({
      timeout: 15_000,
    });
    await expect(page.getByRole("heading", { name: "Not found" })).toHaveCount(0);
    await expect(page.getByText("Not available yet", { exact: true })).toHaveCount(0);
    // The page settles: a failed report is not asked for again and again.
    await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
    await stubs.idle();
    expect(stubs.sent.slice(before).filter((s) => s.path === report).length, path).toBeLessThanOrEqual(3);
  }
});

test("a workspace opened by its name is asked for by its id, the only form the server takes", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.goto("/w/acme/computes");
  await stubs.settled();
  const inWorkspace = stubs.sent.filter((s) => /^\/api\/v1\/w\//.test(s.path));
  expect(inWorkspace.length).toBeGreaterThan(0);
  expect(inWorkspace.filter((s) => !s.path.startsWith(`/api/v1/w/${WORKSPACE.id}/`)).map((s) => s.path)).toEqual([]);
});

test("a workspace opened by its id shows the workspace, not Not found", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.goto(`/w/${WORKSPACE.id}/computes`);
  await stubs.idle();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Computes");
});
