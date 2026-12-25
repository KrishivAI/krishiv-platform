// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Confirm a CLI sign-in: the code from the link in the CLI's form, the request's host, address, place and time;
// Confirm and Deny; an expired code; a signed-out person comes back after sign-in.
import { expect, test } from "@playwright/test";
import { answerWith, ERROR } from "./auth-helpers";
import { stubApi } from "./stubs";

test("shows where the request came from, and Confirm lets the CLI in", async ({ page }) => {
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/me/device-requests/WDJB-MJHT:approve", { status: 204, json: null });
  await page.goto("/device?code=wdjbmjht");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Confirm krishiv login");
  await expect(page.getByText("Signed in as Asha Rao")).toBeVisible();
  await expect(page.getByText("WDJB-MJHT")).toBeVisible();
  await expect(page.getByRole("term")).toHaveText(["Computer", "Network address", "Near", "Asked at"]);
  await expect(page.getByRole("definition")).toHaveText(["priya-mbp", "203.0.113.24", "Pune, India", /\d/]);
  await Promise.all([
    page.waitForRequest((r) => r.method() === "POST" && r.url().endsWith("/WDJB-MJHT:approve")),
    page.getByRole("button", { name: "Confirm sign-in" }).click(),
  ]);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Confirmed");
  await expect(page.getByRole("status")).toHaveText("Go back to your terminal. You can close this tab.");
});

test("the CLI's link fills the code in and approves nothing until Confirm", async ({ page }) => {
  // The exact form of `verification_uri_complete` (identity device_routes.rs; Rust test
  // the_device_links_start_with_the_configured_console_origin): `/device?user_code=XXXX-XXXX`.
  const stubs = await stubApi(page);
  await page.goto("/device?user_code=WDJB-MJHT");
  await expect(page.getByText("WDJB-MJHT")).toBeVisible();
  await expect(page.getByRole("button", { name: "Confirm sign-in" })).toBeVisible();
  expect(stubs.sent.some((s) => s.path.endsWith(":approve"))).toBe(false);
});

test("Deny ends the request", async ({ page }) => {
  const stubs = await stubApi(page);
  await answerWith(page, "POST", "/api/v1/me/device-requests/WDJB-MJHT:deny", { status: 204, json: null });
  await page.goto("/device?code=WDJB-MJHT");
  await page.getByRole("button", { name: "Deny, this was not me" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Denied");
  expect(stubs.sent.some((s) => s.path.endsWith("WDJB-MJHT:approve"))).toBe(false);
});

test("a typed code is looked up in the CLI's form", async ({ page }) => {
  await stubApi(page);
  await page.goto("/device");
  await page.getByLabel("Code shown in your terminal").fill("wdjb mjht");
  await page.getByRole("button", { name: "Continue" }).click();
  await expect(page.getByRole("button", { name: "Confirm sign-in" })).toBeVisible();
});

test("an expired or used code says to run krishiv login again", async ({ page }) => {
  await stubApi(page, { "GET /api/v1/me/device-requests/WDJB-MJHT": { status: 404, json: ERROR("not_found") } });
  await page.goto("/device?code=WDJB-MJHT");
  const alert = page.getByRole("alert");
  await expect(alert).toContainText("This code has expired or was already used");
  await expect(alert).toContainText("Run “krishiv login” again in your terminal for a new code.");
  await expect(page.getByRole("button", { name: "Confirm sign-in" })).toHaveCount(0);
});

test("signed out, sign-in comes back to the same code", async ({ page }) => {
  await stubApi(page, {
    "GET /api/v1/me": { status: 401, json: ERROR("unauthenticated") },
    "GET /api/v1/me/device-requests/WDJB-MJHT": { status: 401, json: ERROR("unauthenticated") },
  });
  await page.goto("/device?code=WDJB-MJHT");
  await expect(page).toHaveURL(/\/login\?next=%2Fdevice%3Fcode%3DWDJB-MJHT$/);
});
