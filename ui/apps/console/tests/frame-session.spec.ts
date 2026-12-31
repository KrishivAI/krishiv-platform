// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The frame when a session ends: sign-out, a 401, and a restricted session's 403.
import { expect, test } from "@playwright/test";
import { answerWith, CHALLENGE, ENROLLED, standInPasskey } from "./auth-helpers";
import { type Overrides, stubApi } from "./stubs";

for (const [item, path] of [
  ["Sign out", "/api/v1/auth/sign-out"],
  ["Sign out everywhere", "/api/v1/me/sessions:revoke-all"],
] as const) {
  test(`${item} posts ${path} and goes to the sign-in page`, async ({ page }) => {
    const stubs = await stubApi(page);
    await page.goto("/w/acme");
    await stubs.settled();
    await page.getByRole("button", { name: /^Signed in as Asha Rao/ }).click();
    await page.getByRole("menuitem", { name: item, exact: true }).click();
    await expect(page).toHaveURL(/\/login$/);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Sign in");
    expect(stubs.sent.filter((s) => s.method === "POST").map((s) => s.path)).toEqual([path]);
  });
}

test("a sign-out the server did not finish stays, says so and quotes the support id", async ({ page }) => {
  const stubs = await stubApi(page, {
    "POST /api/v1/auth/sign-out": {
      status: 500,
      json: { error: { code: "internal", message: "failed", support_id: "s-500" } },
    },
  });
  await page.goto("/w/acme");
  await stubs.settled();
  await page.getByRole("button", { name: /^Signed in as Asha Rao/ }).click();
  await page.getByRole("menuitem", { name: "Sign out", exact: true }).click();
  const alert = page.getByRole("alert");
  await expect(alert).toContainText("Sign-out did not finish: you are still signed in. Try again.");
  await expect(alert).toContainText("s-500");
  await expect(page).toHaveURL(/\/w\/acme$/);
});

test("a sign-out answered 401 (no session left) goes to the sign-in page", async ({ page }) => {
  const stubs = await stubApi(page, {
    "POST /api/v1/auth/sign-out": { status: 401, json: { error: { code: "KRISHIV_UNAUTHENTICATED", message: "x" } } },
  });
  await page.goto("/w/acme");
  await stubs.settled();
  await page.getByRole("button", { name: /^Signed in as Asha Rao/ }).click();
  await page.getByRole("menuitem", { name: "Sign out", exact: true }).click();
  await expect(page).toHaveURL(/\/login$/);
});

test("a 401 goes to /login with the page as next", async ({ page }) => {
  await stubApi(page, {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
      status: 401,
      json: { error: { code: "KRISHIV_UNAUTHENTICATED", message: "signed out", support_id: "s-401" } },
    },
  });
  await page.goto("/w/acme?tab=x");
  await expect(page).toHaveURL(/\/login\?next=%2Fw%2Facme%3Ftab%3Dx$/);
});

test("a restricted session's 403 opens the enrolment, then the page it came for", async ({ page }) => {
  const restricted: Overrides = {
    "GET /api/v1/org/workspaces": {
      status: 403,
      json: {
        error: {
          code: "permission_denied",
          class: "KRISHIV_SECOND_FACTOR_REQUIRED",
          message: "enrol first",
          support_id: "s-403",
        },
      },
    },
  };
  await standInPasskey(page);
  await stubApi(page, restricted);
  await answerWith(page, "POST", "/api/v1/me/credentials/passkey:begin", {
    json: CHALLENGE({
      challenge: "Y2hhbGxlbmdl",
      rp: { name: "Krishiv" },
      user: { id: "dQ", name: "m", displayName: "m" },
      pubKeyCredParams: [{ type: "public-key", alg: -7 }],
    }),
  });
  await answerWith(page, "POST", "/api/v1/me/credentials/passkey:finish", { status: 201, json: ENROLLED("passkey") });
  await page.goto("/w/acme?tab=x");
  await expect(page).toHaveURL(/\/enrol\?next=%2Fw%2Facme%3Ftab%3Dx$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Set up two-step sign-in");
  // Enrolled, the session is full: the workspaces answer again.
  delete restricted["GET /api/v1/org/workspaces"];
  await page.getByRole("button", { name: "Add passkey" }).click();
  await page.getByRole("button", { name: "I have saved them, continue" }).click();
  await expect(page).toHaveURL(/\/w\/acme\?tab=x$/);
});

/**
 * Opens /w/acme, then a release replaces the files: every page chunk it has not loaded answers 404. With
 * `fixed`, the new files are there once the page loads from the server again (a real release); without, they
 * stay missing.
 */

test("a sign-out in one tab takes this browser's other tabs to the sign-in page", async ({ page, context }) => {
  const other = await context.newPage();
  await stubApi(other);
  await other.goto("/w/acme");
  await expect(other.getByRole("button", { name: /^Signed in as Asha Rao/ })).toBeVisible();
  const stubs = await stubApi(page);
  await page.goto("/w/acme");
  await stubs.settled();
  await page.getByRole("button", { name: /^Signed in as Asha Rao/ }).click();
  await page.getByRole("menuitem", { name: "Sign out", exact: true }).click();
  await expect(page).toHaveURL(/\/login$/);
  await expect(other).toHaveURL(/\/login/);
  await expect(other.getByRole("heading", { level: 1 })).toHaveText("Sign in");
});
