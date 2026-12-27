// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The form that creates a compute.
import { expect, test } from "@playwright/test";
import { CAPABILITIES_CREATE_COMPUTE, COMPUTES, SIZES } from "./stubs";
import { open } from "./computes-page";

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
