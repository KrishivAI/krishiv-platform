// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Accept an invitation on the API's shapes: who invited which address, to which organization, until when; `:accept`
// follows the invitation's `methods`: a new password then the forced second step, `{}` then the provider's `https:`
// address (oidc only), or `{}` then a passkey enrolled (passkey only). An unknown, used and expired code answer the
// same `404`, one state.
import { expect, test } from "@playwright/test";
import { AUTHENTICATOR_APP_SERVED, RECOVERY_CODES_SERVED } from "../src/lib/auth/served";
import { answerWith, bodyOf, CHALLENGE, ENROLLED, ERROR, standInPasskey, TOTP } from "./auth-helpers";
import { AUTH_METHODS, INVITATION, stubApi } from "./stubs";
import { fitsEverywhere } from "./widths";

const IDP = "https://idp.example.test/authorize?state=inv";
const NO_PASSWORD = { ...AUTH_METHODS, password: false };

test("says who invited, to which organization and until when", async ({ page }) => {
  await stubApi(page);
  await page.goto("/invite/c0de");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("You were added to Acme");
  await expect(page.getByText("Dana Ito invited you. This invitation expires on Dec 1, 2026.")).toBeVisible();
  await expect(page.getByLabel("Email")).toHaveValue("m***@example.com");
  await expect(page.getByLabel("Email")).toHaveAttribute("readonly", "");
});

test("a reset of someone's sign-in is worded as a reset, never as an addition", async ({ page }) => {
  await stubApi(page);
  await page.route("**/api/v1/auth/invitations/c0de", (r) => r.fulfill({ json: { ...INVITATION, purpose: "reset" } }));
  await page.goto("/invite/c0de");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Set up your sign-in again");
  await expect(
    page.getByText(/^Dana Ito reset your sign-in to Acme\. .* This link works once, until Dec 1, 2026\.$/),
  ).toBeVisible();
  await expect(page.getByText(/You were added|invited you/)).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Set password and continue" })).toBeVisible();
  await fitsEverywhere(page, page.getByRole("main"));
  await expect(page.locator("main")).not.toContainText("Step 1 of");
});

test("a second-step reset asks for the current password, whatever its length", async ({ page }) => {
  await stubApi(page);
  await page.route("**/api/v1/auth/invitations/c0de", (r) =>
    r.fulfill({ json: { ...INVITATION, purpose: "reset", keeps_password: true } }),
  );
  await page.goto("/invite/c0de");
  const password = page.getByLabel("Current password");
  await expect(password).toHaveAttribute("autocomplete", "current-password");
  await expect(page.getByLabel("New password")).toHaveCount(0);
  await password.fill("short");
  await fitsEverywhere(page, page.getByRole("main"));
  const sent = page.waitForRequest("**/api/v1/auth/invitations/c0de:accept");
  await page.getByRole("button", { name: "Set password and continue" }).click();
  expect((await sent).postDataJSON()).toEqual({ password: "short" });
});

test("an email that already has an account says so, and to sign in instead", async ({ page }) => {
  await stubApi(page);
  await page.route("**/api/v1/auth/invitations/c0de:accept", (r) =>
    r.fulfill({ status: 409, json: ERROR("conflict") }),
  );
  await page.goto("/invite/c0de");
  await page.getByLabel("New password").fill("a long enough password");
  await page.getByRole("button", { name: "Set password and continue" }).click();
  await expect(page.getByRole("alert")).toContainText("An account with this email already exists. Sign in instead.");
  await fitsEverywhere(page, page.getByRole("main"));
});

test("a short password is refused before any call", async ({ page }) => {
  await stubApi(page);
  let accepted = false;
  page.on("request", (r) => {
    if (r.url().endsWith(":accept")) accepted = true;
  });
  await page.goto("/invite/c0de");
  await page.getByLabel("New password", { exact: true }).fill("short");
  await page.getByRole("button", { name: "Set password and continue" }).click();
  await expect(page.getByText("Use 8 characters or more.")).toBeVisible();
  expect(accepted).toBe(false);
});

test("a password over the server's 1,024 bytes is refused before any call, under the field", async ({ page }) => {
  await stubApi(page);
  let accepted = false;
  page.on("request", (r) => {
    if (r.url().endsWith(":accept")) accepted = true;
  });
  await page.goto("/invite/c0de");
  // 256 emoji are 1,024 bytes; one more character is over.
  await page.getByLabel("New password", { exact: true }).fill("😀".repeat(256) + "a");
  await page.getByRole("button", { name: "Set password and continue" }).click();
  await expect(page.getByLabel("New password", { exact: true })).toHaveAccessibleDescription(
    "8 characters or more. Use a shorter password.",
  );
  await expect(page.getByLabel("New password", { exact: true })).toHaveAttribute("aria-invalid", "true");
  await expect(page.getByText("This invitation link did not work.", { exact: false })).toHaveCount(0);
  expect(accepted).toBe(false);
});

test("a 400 that names no field says the invitation did not work and whom to ask", async ({ page }) => {
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/invitations/c0de:accept", {
    status: 400,
    json: ERROR("invalid_request"),
  });
  await page.goto("/invite/c0de");
  await page.getByLabel("New password", { exact: true }).fill("a long enough password");
  await page.getByRole("button", { name: "Set password and continue" }).click();
  await expect(page.getByRole("alert")).toHaveText(
    "This invitation link did not work. Ask the person who invited you to send a new one.",
  );
});

test("a password and a one-time code, then the codes and the console", async ({ page }) => {
  test.skip(!AUTHENTICATOR_APP_SERVED, "no authenticator app yet (served.ts)");
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/invitations/c0de:accept", { json: { state: "enrol" } });
  await answerWith(page, "POST", "/api/v1/me/credentials/totp:begin", { json: TOTP });
  await answerWith(page, "POST", "/api/v1/me/credentials/totp:finish", { status: 201, json: ENROLLED("totp") });
  await page.addInitScript(() => localStorage.setItem("krishiv.lastWorkspace", "acme"));
  await page.goto("/invite/c0de");
  await expect(page.locator("main")).toContainText("Step 1 of 3: your account");
  await page.getByLabel("New password", { exact: true }).fill("a long enough password");
  const sent = await bodyOf(page, "/api/v1/auth/invitations/c0de:accept", () =>
    page.getByRole("button", { name: "Set password and continue" }).click(),
  );
  expect(sent).toEqual({ password: "a long enough password" });
  await expect(page.locator("main")).toContainText("Step 2 of 3: two-step sign-in");
  await page.getByLabel("One-time code from an authenticator app").check();
  await page.getByRole("button", { name: "Continue" }).click();
  await page.getByLabel("Code from your authenticator app").fill("123456");
  const code = await bodyOf(page, "/api/v1/me/credentials/totp:finish", () =>
    page.getByRole("button", { name: "Continue" }).click(),
  );
  expect(code).toEqual({ challenge_id: "ch-totp", code: "123456" });
  await expect(page.locator("main")).toContainText("Step 3 of 3: recovery codes");
  await page.getByRole("button", { name: "I have saved them, continue" }).click();
  await expect(page).toHaveURL(/\/w\/acme$/);
});

test("oidc only: accepting sends the browser to the provider", async ({ page }) => {
  await stubApi(page, { "GET /api/v1/auth/invitations/c0de": { json: { ...INVITATION, methods: NO_PASSWORD } } });
  await answerWith(page, "POST", "/api/v1/auth/invitations/c0de:accept", { json: { authorization_url: IDP } });
  await page.route("https://idp.example.test/**", (route) =>
    route.fulfill({ contentType: "text/html", body: "<title>Okta</title>" }),
  );
  await page.goto("/invite/c0de");
  await expect(page.getByLabel("New password", { exact: true })).toHaveCount(0);
  const sent = await bodyOf(page, "/api/v1/auth/invitations/c0de:accept", () =>
    page.getByRole("button", { name: "Continue with Okta" }).click(),
  );
  expect(sent).toEqual({});
  await expect(page).toHaveURL(IDP);
});

test("passkey only: accepting enrols a passkey, then the codes and the console", async ({ page }) => {
  await standInPasskey(page);
  await stubApi(page, {
    "GET /api/v1/auth/invitations/c0de": {
      json: { ...INVITATION, methods: { ...NO_PASSWORD, oidc: [], passkey: true } },
    },
  });
  await answerWith(page, "POST", "/api/v1/auth/invitations/c0de:accept", { json: { state: "enrol" } });
  await answerWith(page, "POST", "/api/v1/me/credentials/passkey:begin", {
    json: CHALLENGE({
      challenge: "Y2hhbGxlbmdl",
      rp: { name: "Krishiv" },
      user: { id: "dQ", name: "m", displayName: "m" },
      pubKeyCredParams: [],
    }),
  });
  await answerWith(page, "POST", "/api/v1/me/credentials/passkey:finish", { status: 201, json: ENROLLED("passkey") });
  await page.addInitScript(() => localStorage.setItem("krishiv.lastWorkspace", "acme"));
  await page.addInitScript(() => localStorage.setItem("krishiv.setupShown", "ws_01jde6x3rgf8xsrbaebxn7q37a"));
  await page.goto("/invite/c0de");
  const sent = await bodyOf(page, "/api/v1/auth/invitations/c0de:accept", () =>
    page.getByRole("button", { name: "Accept and add a passkey" }).click(),
  );
  expect(sent).toEqual({});
  const finish = await bodyOf(page, "/api/v1/me/credentials/passkey:finish", () =>
    page.getByRole("button", { name: "Add passkey" }).click(),
  );
  expect(finish).toEqual({ challenge_id: "ch-passkey", credential: { id: "new-passkey", type: "public-key" } });
  if (RECOVERY_CODES_SERVED) await page.getByRole("button", { name: "I have saved them, continue" }).click();
  await expect(page).toHaveURL(/\/w\/acme$/);
  // What an earlier person's sign-in left here is forgotten: Home may open the setup page for this one.
  expect(await page.evaluate(() => localStorage.getItem("krishiv.setupShown"))).toBeNull();
});

test("an unknown, used or expired code is one state, not an error page", async ({ page }) => {
  await stubApi(page, { "GET /api/v1/auth/invitations/c0de": { status: 404, json: ERROR("not_found") } });
  await page.goto("/invite/c0de");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("This invitation link does not work");
  await expect(
    page.getByText("It may have ended or been used already. Ask the person who invited you to send a new one."),
  ).toBeVisible();
});

test("passkey only: a step that timed out comes back to the invitation, which accepts again", async ({ page }) => {
  await standInPasskey(page);
  await stubApi(page, {
    "GET /api/v1/auth/invitations/c0de": {
      json: { ...INVITATION, methods: { ...NO_PASSWORD, oidc: [], passkey: true } },
    },
  });
  await answerWith(page, "POST", "/api/v1/auth/invitations/c0de:accept", { json: { state: "enrol" } });
  await answerWith(page, "POST", "/api/v1/me/credentials/passkey:begin", {
    status: 401,
    json: ERROR("unauthenticated"),
  });
  await page.goto("/invite/c0de");
  await page.getByRole("button", { name: "Accept and add a passkey" }).click();
  await page.getByRole("button", { name: "Add passkey" }).click();
  await expect(page.getByRole("status").locator("p")).toHaveText(
    "Adding a passkey was not finished. Accept again to continue.",
  );
  await expect(page).toHaveURL(/\/invite\/c0de$/);
  const again = await bodyOf(page, "/api/v1/auth/invitations/c0de:accept", () =>
    page.getByRole("button", { name: "Accept and add a passkey" }).click(),
  );
  expect(again).toEqual({});
  await expect(page.getByRole("button", { name: "Add passkey" })).toBeVisible();
});

test("passkey only on a browser without passkeys: the invitation says so before anything is accepted", async ({
  page,
}) => {
  await page.addInitScript(() => Reflect.deleteProperty(globalThis, "PublicKeyCredential"));
  await stubApi(page, {
    "GET /api/v1/auth/invitations/c0de": {
      json: { ...INVITATION, methods: { ...NO_PASSWORD, oidc: [], passkey: true } },
    },
  });
  const accepts: string[] = [];
  page.on("request", (r) => {
    if (r.url().includes(":accept")) accepts.push(r.url());
  });
  await page.goto("/invite/c0de");
  await expect(page.getByRole("alert")).toHaveText(
    "This organization signs in only with passkeys, and this browser cannot add one. Open this page in a browser that can.",
  );
  await expect(page.getByRole("button", { name: "Accept and add a passkey" })).toHaveCount(0);
  expect(accepts).toEqual([]);
});

test("a password of spaces only is refused before any call", async ({ page }) => {
  const stubs = await stubApi(page);
  await page.goto("/invite/c0de");
  await page.getByLabel("New password", { exact: true }).fill(" ".repeat(12));
  await page.getByRole("button", { name: "Set password and continue" }).click();
  await expect(page.getByText("Use a password that is not only spaces.")).toBeVisible();
  expect(stubs.sent.some((s) => s.path.endsWith(":accept"))).toBe(false);
});

test("the masked address is explained, and shown whole once the invitation is accepted", async ({ page }) => {
  await standInPasskey(page);
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/invitations/c0de:accept", {
    json: { state: "enrol", email: "maria@example.com" },
  });
  await page.goto("/invite/c0de");
  await page.getByRole("button", { name: "Help: Email" }).click();
  await expect(
    page.getByText("Part of the address is hidden until you continue. Is it not yours? Ask Dana Ito."),
  ).toBeVisible();
  await page.keyboard.press("Escape");
  await page.getByLabel("New password", { exact: true }).fill("a long enough password");
  await page.getByRole("button", { name: "Set password and continue" }).click();
  await expect(page.getByText("You sign in as maria@example.com.")).toBeVisible();
});
