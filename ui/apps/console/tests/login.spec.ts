// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Sign in on the API's shapes: the methods name no person or host; SSO hands the browser the provider's `https:` address
// and nothing else; a person not added is told to ask the organization's administrator; a password then a one-time
// code, a recovery code (typed on a phone's text keyboard) or a passkey, or the forced enrolment of a session with no
// second step (`me/credentials/totp:begin|finish`); one sentence for a wrong password; a `429` names the wait from
// `Retry-After`; `next` only of this origin; every visible string from the catalog.
import { expect, test } from "@playwright/test";
import { AUTHENTICATOR_APP_SERVED } from "../src/lib/auth/served";
import { answerWith, bodyOf, CHALLENGE, ENROLLED, ERROR, standInPasskey, TOTP } from "./auth-helpers";
import { AUTH_METHODS, stubApi, type Overrides } from "./stubs";

const PASSKEY_METHODS = { ...AUTH_METHODS, oidc: [], passkey: true };
const IDP = "https://idp.example.test/authorize?state=s1";

async function signIn(page: import("@playwright/test").Page) {
  await page.getByLabel("Email").fill("asha@example.com");
  await page.getByLabel("Password", { exact: true }).fill("correct horse battery");
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
}

test("shows the provider first, then email and password, and no person's name", async ({ page }) => {
  await stubApi(page);
  await page.goto("/login");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Sign in");
  await expect(page.getByRole("button")).toHaveText(["Continue with Okta", "Sign in"]);
  // Who resets a password is on the page, and in the field's description.
  const forgot = "Forgot it? Ask your organization's admin.";
  await expect(page.getByText(forgot)).toBeVisible();
  await expect(page.getByLabel("Password", { exact: true })).toHaveAccessibleDescription(forgot);
});

test("no password sign-in hides the form", async ({ page }) => {
  await stubApi(page, {
    "GET /api/v1/auth/methods": { json: { ...AUTH_METHODS, password: false } },
  });
  await page.goto("/login");
  await expect(page.getByRole("button")).toHaveText(["Continue with Okta"]);
  await expect(page.getByLabel("Password", { exact: true })).toHaveCount(0);
});

test("SSO sends the browser to the provider's https address", async ({ page }) => {
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/oidc/okta:begin", { json: { authorization_url: IDP } });
  await page.route("https://idp.example.test/**", (route) =>
    route.fulfill({ contentType: "text/html", body: "<title>Okta</title>" }),
  );
  await page.goto("/login?next=%2Fw%2Facme");
  await page.getByRole("button", { name: "Continue with Okta" }).click();
  await expect(page).toHaveURL(IDP);
});

test("a provider address that is not https is refused", async ({ page }) => {
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/oidc/okta:begin", {
    json: { authorization_url: "javascript:alert(1)" },
  });
  await page.goto("/login");
  await page.getByRole("button", { name: "Continue with Okta" }).click();
  await expect(page.getByRole("alert")).toHaveText("That did not work. Try again.");
  await expect(page).toHaveURL(/\/login$/);
});

test("a person nobody added is told to ask the administrator, never 'invalid credentials'", async ({ page }) => {
  await stubApi(page);
  await page.goto("/login?error=not_added");
  const alert = page.getByRole("alert");
  await expect(alert).toContainText("You have not been added yet.");
  await expect(alert).toContainText("Ask an admin of your organization to add you, then sign in again.");
  await expect(alert).not.toContainText(/invalid/i);
});

test("a password signs in and opens `next`; another origin's `next` is ignored", async ({ page }) => {
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/password", { json: { state: "signed_in" } });
  await page.goto("/login?next=%2Fw%2Fbeta");
  const sent = await bodyOf(page, "/api/v1/auth/password", () => signIn(page));
  expect(sent).toEqual({ email: "asha@example.com", password: "correct horse battery" });
  await expect(page).toHaveURL(/\/w\/beta$/);

  await page.goto("/login?next=%2F%2Fevil.example.com");
  await signIn(page);
  await expect(page).toHaveURL(/\/w\/(acme|beta)$/); // `/`, which opens a workspace
});

test("a wrong password and an unknown name read the same; a rate limit names the wait", async ({ page }) => {
  await stubApi(page);
  await answerWith(
    page,
    "POST",
    "/api/v1/auth/password",
    { status: 401, json: ERROR("unauthenticated") },
    { status: 429, json: ERROR("rate_limited"), headers: { "Retry-After": "600" } },
    { status: 429, json: ERROR("rate_limited") },
  );
  await page.goto("/login");
  await signIn(page);
  await expect(page.getByRole("alert")).toHaveText("That email and password do not match an account here.");
  await signIn(page);
  await expect(page.getByRole("alert")).toHaveText("Too many attempts. Try again in 10 minutes.");
  await signIn(page);
  await expect(page.getByRole("alert")).toHaveText("Too many attempts. Try again later.");
});

test("a 400 that names no field asks for the email address and password", async ({ page }) => {
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/password", { status: 400, json: ERROR("invalid_request") });
  await page.goto("/login");
  await signIn(page);
  await expect(page.getByRole("alert")).toHaveText("Enter your email address and password.");
});

test("the second step: a wrong one-time code, then the right one", async ({ page }) => {
  test.skip(!AUTHENTICATOR_APP_SERVED, "no authenticator app yet (served.ts)");
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/password", { json: { state: "second_step" } });
  await answerWith(
    page,
    "POST",
    "/api/v1/auth/totp",
    { status: 401, json: ERROR("unauthenticated") },
    { json: { state: "signed_in" } },
  );
  await page.goto("/login?next=%2Fw%2Facme");
  await signIn(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Two-step sign-in");
  await page.getByLabel("Code from your authenticator app").fill("123456");
  await page.getByRole("button", { name: "Continue" }).click();
  await expect(page.getByRole("alert")).toHaveText(
    "That code did not work. Codes change every 30 seconds, so type the one your app shows now.",
  );
  const sent = await bodyOf(page, "/api/v1/auth/totp", () => page.getByRole("button", { name: "Continue" }).click());
  expect(sent).toEqual({ code: "123456" });
  await expect(page).toHaveURL(/\/w\/acme$/);
});

test("no authenticator app: the second step is the passkey or a recovery code", async ({ page }) => {
  test.skip(AUTHENTICATOR_APP_SERVED, "the release serves the authenticator app");
  await standInPasskey(page);
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/password", { json: { state: "second_step" } });
  await page.goto("/login?next=%2Fw%2Facme");
  await signIn(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Two-step sign-in");
  await expect(page.getByRole("button", { name: "Use your passkey" })).toBeVisible();
  await expect(page.getByLabel("Code from your authenticator app")).toHaveCount(0);
  await expect(page.getByLabel("Recovery code")).toHaveCount(0);
  await expect(page.locator("main")).toContainText(
    "Lost your passkey? Whoever runs the Krishiv server can make you a recovery link with “krishiv admin init --recover”",
  );
  await answerWith(page, "POST", "/api/v1/auth/totp", { json: { state: "signed_in" } });
  await page.getByRole("button", { name: "Use a recovery code" }).click();
  await expect(page.getByLabel("Recovery code")).toBeFocused();
  await page.getByLabel("Recovery code").fill("abcd-efgh-ijkm-nop2");
  const sent = await bodyOf(page, "/api/v1/auth/totp", () => page.getByRole("button", { name: "Continue" }).click());
  expect(sent).toEqual({ code: "abcd-efgh-ijkm-nop2" });
  await expect(page).toHaveURL(/\/w\/acme$/);
});

test("the second step offers what the person has: an app only, no passkey", async ({ page }) => {
  test.skip(!AUTHENTICATOR_APP_SERVED, "no authenticator app yet (served.ts)");
  await standInPasskey(page);
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/password", { json: { state: "second_step", second_steps: ["totp"] } });
  await page.goto("/login");
  await signIn(page);
  await expect(page.getByLabel("Code from your authenticator app")).toBeVisible();
  await expect(page.getByRole("button", { name: "Use your passkey" })).toHaveCount(0);
});

test("the second step offers what the person has: a passkey only, and a recovery code on request", async ({ page }) => {
  await standInPasskey(page);
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/password", {
    json: { state: "second_step", second_steps: ["passkey"] },
  });
  await answerWith(page, "POST", "/api/v1/auth/totp", { json: { state: "signed_in" } });
  await page.goto("/login?next=%2Fw%2Facme");
  await signIn(page);
  await expect(page.getByRole("button", { name: "Use your passkey" })).toBeVisible();
  await expect(page.getByLabel("Code from your authenticator app")).toHaveCount(0);
  await expect(page.locator("main")).toContainText("Ask an admin of your organization to reset your second step.");
  await page.getByRole("button", { name: "Use a recovery code" }).click();
  await expect(page.getByLabel("Recovery code")).toBeFocused();
  await page.getByLabel("Recovery code").fill("abcd-efgh-ijkm-nop2");
  const sent = await bodyOf(page, "/api/v1/auth/totp", () => page.getByRole("button", { name: "Continue" }).click());
  expect(sent).toEqual({ code: "abcd-efgh-ijkm-nop2" });
  await expect(page).toHaveURL(/\/w\/acme$/);
});

test("the second step offers both when the answer names no steps", async ({ page }) => {
  test.skip(!AUTHENTICATOR_APP_SERVED, "no authenticator app yet (served.ts)");
  await standInPasskey(page);
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/password", { json: { state: "second_step" } });
  await page.goto("/login");
  await signIn(page);
  await expect(page.getByLabel("Code from your authenticator app")).toBeVisible();
  await expect(page.getByRole("button", { name: "Use your passkey" })).toBeVisible();
});

test("no authenticator app: an enrolment at sign-in adds a passkey, then shows the codes", async ({ page }) => {
  test.skip(AUTHENTICATOR_APP_SERVED, "the release serves the authenticator app");
  await standInPasskey(page);
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/password", { json: { state: "enrol" } });
  await answerWith(page, "POST", "/api/v1/me/credentials/passkey:begin", {
    json: CHALLENGE({
      challenge: "Y2hhbGxlbmdl",
      rp: { name: "Krishiv" },
      user: { id: "dS0x", name: "asha@example.com", displayName: "Asha Rao" },
      pubKeyCredParams: [{ type: "public-key", alg: -7 }],
    }),
  });
  await answerWith(page, "POST", "/api/v1/me/credentials/passkey:finish", { status: 201, json: ENROLLED("passkey") });
  await page.goto("/login?next=%2Fw%2Facme");
  await signIn(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Set up two-step sign-in");
  await expect(page.getByRole("radio")).toHaveCount(0);
  await page.getByRole("button", { name: "Add passkey" }).click();
  await page.getByRole("button", { name: "I have saved them, continue" }).click();
  await expect(page).toHaveURL(/\/w\/acme$/);
});

test.describe("a recovery code on a phone", () => {
  test.skip(!AUTHENTICATOR_APP_SERVED, "no authenticator app yet (served.ts)");
  test.use({ viewport: { width: 390, height: 844 } });

  test("someone without their phone switches to a recovery code, which a text keyboard can type", async ({ page }) => {
    await stubApi(page);
    await answerWith(page, "POST", "/api/v1/auth/password", { json: { state: "second_step" } });
    await answerWith(
      page,
      "POST",
      "/api/v1/auth/totp",
      { status: 401, json: ERROR("unauthenticated") },
      { json: { state: "signed_in" } },
    );
    await page.goto("/login?next=%2Fw%2Facme");
    await signIn(page);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Two-step sign-in");
    const appCode = page.getByLabel("Code from your authenticator app");
    await expect(appCode).toHaveAttribute("inputmode", "numeric");
    await expect(
      page.getByText("No phone and no recovery codes? Ask an admin of your organization to reset your sign-in."),
    ).toBeVisible();
    const toRecovery = page.getByRole("button", { name: "Lost your phone? Use a recovery code" });
    await expect(toRecovery).toBeInViewport();
    await toRecovery.click();

    const field = page.getByLabel("Recovery code");
    await expect(field).toBeFocused();
    await expect(field).toHaveAttribute("inputmode", "text");
    await expect(field).toHaveAttribute("autocapitalize", "none");
    await expect(field).toHaveAttribute("autocomplete", "off");
    await expect(field).toHaveAttribute("placeholder", "abcd-efgh-ijkl-mnop");
    await expect(page.getByLabel("Code from your authenticator app")).toHaveCount(0);

    await field.fill("abcd-efgh-ijkm-nop2");
    await page.getByRole("button", { name: "Continue" }).click();
    await expect(page.getByRole("alert")).toHaveText(
      "That recovery code did not work. Each code works once: try another one from your list.",
    );
    await field.fill(" WXYZ-2345-67AB-CDEF ");
    const sent = await bodyOf(page, "/api/v1/auth/totp", () => page.getByRole("button", { name: "Continue" }).click());
    // Sent as typed (trimmed): the server folds case and drops the dashes.
    expect(sent).toEqual({ code: "WXYZ-2345-67AB-CDEF" });
    await expect(page).toHaveURL(/\/w\/acme$/);
  });

  test("switching back to the app's code clears what was typed and its refusal", async ({ page }) => {
    await stubApi(page);
    await answerWith(page, "POST", "/api/v1/auth/password", { json: { state: "second_step" } });
    await answerWith(page, "POST", "/api/v1/auth/totp", { status: 401, json: ERROR("unauthenticated") });
    await page.goto("/login");
    await signIn(page);
    await page.getByRole("button", { name: "Lost your phone? Use a recovery code" }).click();
    await page.getByLabel("Recovery code").fill("abcd-efgh-ijkm-nop2");
    await page.getByRole("button", { name: "Continue" }).click();
    await expect(page.getByRole("alert")).toContainText("That recovery code did not work.");
    await page.getByRole("button", { name: "Use a code from your authenticator app" }).click();
    const appCode = page.getByLabel("Code from your authenticator app");
    await expect(appCode).toBeFocused();
    await expect(appCode).toHaveValue("");
    await expect(appCode).toHaveAttribute("inputmode", "numeric");
    await expect(appCode).toHaveAttribute("autocomplete", "one-time-code");
    await expect(appCode).not.toHaveAttribute("placeholder");
    await expect(page.getByRole("alert")).toHaveCount(0);
  });
});

test("a passkey signs in without a password, naming its challenge", async ({ page }) => {
  await standInPasskey(page);
  await stubApi(page, { "GET /api/v1/auth/methods": { json: PASSKEY_METHODS } });
  await answerWith(page, "POST", "/api/v1/auth/passkey:begin", {
    json: CHALLENGE({ challenge: "Y2hhbGxlbmdl", rpId: "127.0.0.1", allowCredentials: [] }),
  });
  await answerWith(page, "POST", "/api/v1/auth/passkey:finish", { json: { state: "signed_in" } });
  await page.goto("/login?next=%2Fw%2Facme");
  const sent = await bodyOf(page, "/api/v1/auth/passkey:finish", () =>
    page.getByRole("button", { name: "Sign in with a passkey" }).click(),
  );
  expect(sent).toEqual({ challenge_id: "ch-passkey", credential: { id: "signed-challenge", type: "public-key" } });
  await expect(page).toHaveURL(/\/w\/acme$/);
});

test("a passkey the server refuses reads as the passkey's sentence, not the password's", async ({ page }) => {
  await standInPasskey(page);
  await stubApi(page, { "GET /api/v1/auth/methods": { json: { ...PASSKEY_METHODS, password: false } } });
  await answerWith(page, "POST", "/api/v1/auth/passkey:begin", { json: CHALLENGE({ challenge: "Y2hhbGxlbmdl" }) });
  await answerWith(page, "POST", "/api/v1/auth/passkey:finish", { status: 401, json: ERROR("unauthenticated") });
  await page.goto("/login");
  await page.getByRole("button", { name: "Sign in with a passkey" }).click();
  await expect(page.getByRole("alert")).toHaveText(
    "That passkey was not accepted here. Try again with a passkey you added to Krishiv.",
  );
});

test("a closed passkey prompt says so and leaves the other ways", async ({ page }) => {
  await page.addInitScript(() => {
    Object.defineProperty(navigator, "credentials", {
      value: { get: async () => Promise.reject(new DOMException("closed", "NotAllowedError")) },
    });
  });
  await stubApi(page, { "GET /api/v1/auth/methods": { json: PASSKEY_METHODS } });
  await answerWith(page, "POST", "/api/v1/auth/passkey:begin", { json: CHALLENGE({ challenge: "Y2hhbGxlbmdl" }) });
  await page.goto("/login");
  await page.getByRole("button", { name: "Sign in with a passkey" }).click();
  await expect(page.getByRole("alert")).toHaveText("The passkey prompt was closed. Try again, or use another way.");
  await expect(page.getByLabel("Password", { exact: true })).toBeVisible();
});

test("a session with no second step enrols one first, then shows the recovery codes once", async ({ page }) => {
  test.skip(!AUTHENTICATOR_APP_SERVED, "no authenticator app yet (served.ts)");
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/password", { json: { state: "enrol" } });
  await answerWith(page, "POST", "/api/v1/me/credentials/totp:begin", { json: TOTP });
  await answerWith(page, "POST", "/api/v1/me/credentials/totp:finish", { status: 201, json: ENROLLED("totp") });
  await page.goto("/login?next=%2Fw%2Facme");
  await signIn(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Set up two-step sign-in");
  // Only setup is a numbered flow: a sign-in's enrolment names no step.
  await expect(page.locator(".auth-step")).toHaveCount(0);
  // Chromium has the JSON forms of WebAuthn, so the choice is offered.
  await page.getByLabel("One-time code from an authenticator app").check();
  await Promise.all([
    page.waitForRequest((r) => r.url().endsWith("/api/v1/me/credentials/totp:begin") && r.method() === "POST"),
    page.getByRole("button", { name: "Continue" }).click(),
  ]);
  await expect(page.getByText("JBSWY3DPEHPK3PXP")).toBeVisible();
  await expect(page.getByRole("link", { name: "Open in an authenticator app" })).toHaveAttribute("href", TOTP.uri);
  await page.getByLabel("Code from your authenticator app").fill("654321");
  const code = await bodyOf(page, "/api/v1/me/credentials/totp:finish", () =>
    page.getByRole("button", { name: "Continue" }).click(),
  );
  expect(code).toEqual({ challenge_id: "ch-totp", code: "654321" });
  await expect(page.getByRole("list", { name: "Your recovery codes" }).getByRole("listitem")).toHaveCount(10);
  await page.getByRole("button", { name: "I have saved them, continue" }).click();
  await expect(page).toHaveURL(/\/w\/acme$/);
});

test("a session that ends during enrolment goes back to the form, which says to sign in again", async ({ page }) => {
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/password", { json: { state: "enrol" } });
  await answerWith(page, "POST", "/api/v1/me/credentials/passkey:begin", {
    status: 401,
    json: ERROR("unauthenticated"),
  });
  await page.goto("/login");
  await signIn(page);
  await page.getByRole("button", { name: "Add passkey" }).click();
  await expect(page.getByRole("status")).toHaveText(
    "You did not finish adding a second step. Sign in again to finish it.",
  );
  // The password is not kept after its call: the form starts empty.
  await expect(page.getByLabel("Password", { exact: true })).toHaveValue("");
});

test("passkey only: the enrolment offers only a passkey", async ({ page }) => {
  await stubApi(page, { "GET /api/v1/auth/methods": { json: { ...PASSKEY_METHODS, password: false } } });
  await page.goto("/enrol");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Set up two-step sign-in");
  await expect(page.getByRole("button", { name: "Add passkey" })).toBeVisible();
  await expect(page.getByLabel("One-time code from an authenticator app")).toHaveCount(0);
});

test("/enrol with no session left goes to sign in, keeping next", async ({ page }) => {
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/me/credentials/passkey:begin", {
    status: 401,
    json: ERROR("unauthenticated"),
  });
  await page.goto("/enrol?next=%2Fw%2Facme");
  await page.getByRole("button", { name: "Add passkey" }).click();
  await expect(page).toHaveURL(/\/login\?next=%2Fw%2Facme&session=ended$/);
  await expect(page.getByRole("status")).toHaveText(
    "You did not finish adding a second step. Sign in again to finish it.",
  );
});

test("passkey only: /enrol with no session left says to open the link again, not to sign in", async ({ page }) => {
  await standInPasskey(page);
  await stubApi(page, { "GET /api/v1/auth/methods": { json: { ...PASSKEY_METHODS, password: false } } });
  await answerWith(page, "POST", "/api/v1/me/credentials/passkey:begin", {
    status: 401,
    json: ERROR("unauthenticated"),
  });
  await page.goto("/enrol");
  await page.getByRole("button", { name: "Add passkey" }).click();
  await expect(page).toHaveURL(/\/login\?session=reopen$/);
  await expect(page.getByRole("status")).toHaveText(
    "Adding a passkey was not finished. Open your invitation or reset link again to continue.",
  );
});

test("the methods' error says to try again, with the support id and a button that loads them", async ({ page }) => {
  const overrides: Overrides = {
    "GET /api/v1/auth/methods": { status: 503, json: ERROR("unavailable") },
  };
  await stubApi(page, overrides);
  await page.goto("/login");
  const alert = page.getByRole("alert");
  await expect(alert).toContainText("The sign-in page could not load. Try again in a moment.", { timeout: 15_000 });
  await expect(alert).toContainText("4bf92f35");
  await expect(alert).not.toContainText("—");
  delete overrides["GET /api/v1/auth/methods"];
  await alert.getByRole("button", { name: "Try again" }).click();
  await expect(page.getByLabel("Password", { exact: true })).toBeVisible();
});

test.describe("pseudo-locale", () => {
  test.use({ locale: "en-XA" });

  test("every visible string comes from the catalog", async ({ page }) => {
    await stubApi(page);
    await page.goto("/login");
    await expect(page.locator("html")).toHaveAttribute("lang", "en-XA");
    await expect(page.getByRole("heading", { level: 1 })).toHaveText(/^\[Šîgñ îñ ·+\]$/);
    const untranslated = await page.evaluate(() => {
      const out: string[] = [];
      const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
      for (let n = walker.nextNode(); n; n = walker.nextNode()) {
        const text = n.textContent?.trim() ?? "";
        const el = n.parentElement;
        if (!text || !el || el.closest("script") || el.id === "svelte-announcer") continue;
        // Pseudo text is bracketed; a provider's name from the server sits inside.
        if (!/^\[.*\]$/.test(text)) out.push(text);
      }
      return out;
    });
    expect(untranslated).toEqual([]);
    expect(await page.title()).toMatch(/^\[Šîgñ îñ ·+\] · \[Krîšhîv Çöñšölé ·+\]$/);
  });
});

test("where the passkey is the only way, a closed prompt names no other one", async ({ page }) => {
  await page.addInitScript(() => {
    Object.defineProperty(navigator, "credentials", {
      value: { get: async () => Promise.reject(new DOMException("closed", "NotAllowedError")) },
    });
  });
  await stubApi(page, { "GET /api/v1/auth/methods": { json: { ...PASSKEY_METHODS, password: false } } });
  await answerWith(page, "POST", "/api/v1/auth/passkey:begin", { json: CHALLENGE({ challenge: "Y2hhbGxlbmdl" }) });
  await page.goto("/login");
  await page.getByRole("button", { name: "Sign in with a passkey" }).click();
  await expect(page.getByRole("alert")).toHaveText("The passkey prompt was closed. Try again.");
});

test("before the install is set up the page says how to go on, without a form", async ({ page }) => {
  await stubApi(page, { "GET /api/v1/auth/methods": { json: { ...AUTH_METHODS, setup_needed: true } } });
  await page.goto("/login");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Krishiv is not set up yet");
  await expect(page.locator("main")).toContainText("“krishiv admin init”");
  await expect(page.locator("main").getByRole("textbox")).toHaveCount(0);
  await expect(page.locator("main").getByRole("button")).toHaveCount(0);
});

test("a reload at the second step starts over and says so once", async ({ page }) => {
  await standInPasskey(page);
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/password", {
    json: { state: "second_step", second_steps: ["passkey"] },
  });
  const said = page.getByText("You had not finished signing in, so it starts again here.");
  await page.goto("/login");
  await expect(page.getByLabel("Email")).toBeVisible();
  await expect(said).toHaveCount(0);
  await signIn(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Two-step sign-in");
  await page.reload();
  await expect(said).toBeVisible();
  await expect(page.getByLabel("Email")).toBeVisible();
  await page.reload();
  await expect(page.getByLabel("Email")).toBeVisible();
  await expect(said).toHaveCount(0);
});

test("a second step left by a link explains nothing at the next visit", async ({ page }) => {
  await standInPasskey(page);
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/password", {
    json: { state: "second_step", second_steps: ["passkey"] },
  });
  const follow = (href: string) =>
    page.locator("main").evaluate((main, to) => {
      const a = Object.assign(document.createElement("a"), { href: to });
      main.append(a);
      a.click();
    }, href);
  await page.goto("/login");
  await signIn(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Two-step sign-in");
  await follow("/setup/c0de");
  await expect(page).toHaveURL(/\/setup\/c0de$/);
  await expect(page.getByRole("heading", { level: 1 })).not.toHaveText("Two-step sign-in");
  await follow("/login");
  await expect(page.getByLabel("Email")).toBeVisible();
  await expect(page.getByText("You had not finished signing in")).toHaveCount(0);
});
