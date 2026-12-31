// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Confirm a CLI sign-in: the code from the link in the CLI's form, the request's host, address, place and time;
// Confirm and Deny; an expired code; a signed-out person comes back after sign-in.
import { expect, test } from "@playwright/test";
import { answerWith, ERROR } from "./auth-helpers";
import { stubApi } from "./stubs";
import { fitsEverywhere } from "./widths";

test("shows where the request came from, and Confirm lets the CLI in", async ({ page }) => {
  await page.clock.setFixedTime(new Date("2026-11-28T18:22:00Z"));
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/me/device-requests/WDJB-MJHT:approve", { status: 204, json: null });
  await page.goto("/device?code=wdjbmjht");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Is this you?");
  await expect(page.getByText("A program wants to sign in as Asha Rao.")).toBeVisible();
  await expect(page.getByText("WDJB-MJHT")).toBeVisible();
  // The computer, then where it is, its address and how long ago it asked.
  await expect(page.getByRole("main").getByRole("listitem")).toHaveText(
    /priya-mbp\s*Pune, India · 203\.0\.113\.24 · 1 minute ago/,
  );
  await Promise.all([
    page.waitForRequest((r) => r.method() === "POST" && r.url().endsWith("/WDJB-MJHT:approve")),
    page.getByRole("button", { name: "Yes, sign in" }).click(),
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
  await expect(page.getByRole("button", { name: "Yes, sign in" })).toBeVisible();
  expect(stubs.sent.some((s) => s.path.endsWith(":approve"))).toBe(false);
});

test("Deny ends the request", async ({ page }) => {
  const stubs = await stubApi(page);
  await answerWith(page, "POST", "/api/v1/me/device-requests/WDJB-MJHT:deny", { status: 204, json: null });
  await page.goto("/device?code=WDJB-MJHT");
  await page.getByRole("button", { name: "No, this is not me" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Denied");
  expect(stubs.sent.some((s) => s.path.endsWith("WDJB-MJHT:approve"))).toBe(false);
});

test("a typed code is looked up in the CLI's form", async ({ page }) => {
  await stubApi(page);
  await page.goto("/device");
  await page.getByLabel("Code shown in your terminal").fill("wdjb mjht");
  await page.getByRole("button", { name: "Continue" }).click();
  await expect(page.getByRole("button", { name: "Yes, sign in" })).toBeVisible();
});

test("an expired or used code says to run krishiv login again", async ({ page }) => {
  await stubApi(page, { "GET /api/v1/me/device-requests/WDJB-MJHT": { status: 404, json: ERROR("not_found") } });
  await page.goto("/device?code=WDJB-MJHT");
  const alert = page.getByRole("alert");
  await expect(alert).toContainText("This code has expired or was already used");
  await expect(alert).toContainText("Run “krishiv login” again in your terminal for a new code.");
  await expect(page.getByRole("button", { name: "Yes, sign in" })).toHaveCount(0);
});

const REQUEST = "GET /api/v1/me/device-requests/WDJB-MJHT";

test("a typed code nobody asked for stays in the field, with what to do", async ({ page }) => {
  const stubs = await stubApi(page, { [REQUEST]: { status: 404, json: ERROR("not_found") } });
  await page.goto("/device");
  const field = page.getByLabel("Code shown in your terminal");
  await field.fill("wdjb mjht");
  await page.getByRole("button", { name: "Continue" }).click();
  await expect(field).toHaveAccessibleDescription(
    "No sign-in request has this code. Check the code in your terminal and type it again.",
  );
  await expect(field).toHaveValue("wdjb mjht");
  await expect(field).toBeFocused();
  await expect(field).toHaveAttribute("aria-invalid", "true");
  await expect(page.getByRole("alert")).toHaveCount(0);
  await fitsEverywhere(page, page.locator("form"));
  // The same code again is asked again, not ignored.
  const reads = () => stubs.sent.filter((s) => s.path.endsWith("/WDJB-MJHT")).length;
  const before = reads();
  await page.getByRole("button", { name: "Continue" }).click();
  await expect.poll(reads).toBeGreaterThan(before);
  await expect(field).toHaveAccessibleDescription(/^No sign-in request has this code/);
});

test("after an expired link, another code can be typed", async ({ page }) => {
  await stubApi(page, {
    "GET /api/v1/me/device-requests/AAAA-BBBB": { status: 410, json: ERROR("gone") },
  });
  await page.goto("/device?user_code=AAAA-BBBB");
  await expect(page.getByRole("alert")).toContainText("This code has expired or was already used");
  await page.getByRole("button", { name: "Use another code" }).click();
  const field = page.getByLabel("Code shown in your terminal");
  await expect(field).toBeFocused();
  await expect(field).toHaveValue("");
  await field.fill("WDJB-MJHT");
  await page.keyboard.press("Enter");
  await expect(page.getByRole("button", { name: "Yes, sign in" })).toBeVisible();
});

test("too many lookups offer no button that would only fail again", async ({ page }) => {
  await stubApi(page, { [REQUEST]: { status: 429, json: ERROR("rate_limited") } });
  await page.goto("/device?user_code=WDJB-MJHT");
  await expect(page.getByRole("alert")).toBeVisible();
  await expect(page.getByRole("button", { name: "Try again" })).toHaveCount(0);
});

test("signed out, sign-in comes back to the same code", async ({ page }) => {
  await stubApi(page, {
    "GET /api/v1/me": { status: 401, json: ERROR("unauthenticated") },
    "GET /api/v1/me/device-requests/WDJB-MJHT": { status: 401, json: ERROR("unauthenticated") },
  });
  await page.goto("/device?code=WDJB-MJHT");
  await expect(page).toHaveURL(/\/login\?next=%2Fdevice%3Fcode%3DWDJB-MJHT$/);
});
