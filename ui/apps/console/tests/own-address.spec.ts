// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pages before sign-in and the profile, open at another address than the console's own (`console_url`): no passkey is offered, the
// page says why and links to itself at the right address; every other way stays.
import { expect, test, type Page } from "@playwright/test";
import { AUTHENTICATOR_APP_SERVED } from "../src/lib/auth/served";
import { answerWith, standInPasskey } from "./auth-helpers";
import { AUTH_METHODS, INVITATION, stubApi } from "./stubs";

const OWN = "https://console.example.com";
const PASSKEY_METHODS = { ...AUTH_METHODS, oidc: [], passkey: true };
const said = (page: Page) => page.getByText("Passkeys do not work at this address");

async function open(page: Page, path: string, methods: object = PASSKEY_METHODS) {
  await standInPasskey(page);
  await stubApi(page, { "GET /api/v1/auth/methods": { json: { ...methods, console_url: OWN } } });
  await page.goto(path);
}
async function link(page: Page, path: string) {
  await expect(said(page)).toBeVisible();
  await expect(page.getByRole("link", { name: OWN })).toHaveAttribute("href", OWN + path);
}
async function signIn(page: Page) {
  await page.getByLabel("Email").fill("asha@example.com");
  await page.getByLabel("Password", { exact: true }).fill("correct horse battery");
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
}

test("sign-in offers the password only, and links to itself with where to go next", async ({ page }) => {
  await open(page, "/login?next=%2Fw%2Facme");
  await link(page, "/login?next=%2Fw%2Facme");
  await expect(page.getByLabel("Password", { exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "Sign in with a passkey" })).toHaveCount(0);
});

test("at the console's own address nothing is said and the passkey is offered", async ({ page, baseURL }) => {
  await standInPasskey(page);
  await stubApi(page, { "GET /api/v1/auth/methods": { json: { ...PASSKEY_METHODS, console_url: baseURL } } });
  await page.goto("/login");
  await expect(page.getByRole("button", { name: "Sign in with a passkey" })).toBeVisible();
  await expect(said(page)).toHaveCount(0);
});

test("the second step says so for a passkey, and still takes a recovery code", async ({ page }) => {
  await open(page, "/login");
  await answerWith(page, "POST", "/api/v1/auth/password", {
    json: { state: "second_step", second_steps: ["passkey"] },
  });
  await signIn(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Two-step sign-in");
  await link(page, "/login");
  await expect(page.getByRole("button", { name: "Use your passkey" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Use a recovery code" })).toBeVisible();
});

test("an enrolment at sign-in says so and adds no passkey", async ({ page }) => {
  await open(page, "/login", { ...PASSKEY_METHODS, authenticator_app: false });
  await answerWith(page, "POST", "/api/v1/auth/password", { json: { state: "enrol" } });
  await signIn(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Set up two-step sign-in");
  await link(page, "/login");
  await expect(page.getByRole("button", { name: "Add passkey" })).toHaveCount(0);
});

test("setup says so before the link is used", async ({ page }) => {
  await open(page, "/setup/c0de", { ...PASSKEY_METHODS, authenticator_app: false });
  await link(page, "/setup/c0de");
});

test("setup with an authenticator app goes on without a passkey", async ({ page }) => {
  test.skip(!AUTHENTICATOR_APP_SERVED, "no authenticator app yet (served.ts)");
  await open(page, "/setup/c0de");
  await link(page, "/setup/c0de");
  await expect(page.getByLabel("Passkey on this device (recommended)")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Continue" })).toBeEnabled();
});

test("a passkey-only invitation says so before anything is accepted", async ({ page }) => {
  await open(page, "/login");
  await answerWith(page, "GET", "/api/v1/auth/invitations/c0de", {
    json: { ...INVITATION, methods: { ...PASSKEY_METHODS, password: false, authenticator_app: false } },
  });
  await page.goto("/invite/c0de");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("You were added to Acme");
  await link(page, "/invite/c0de");
  await expect(page.getByRole("button", { name: /passkey/ })).toHaveCount(0);
});

test("the profile says so and adds no passkey, and still lists them", async ({ page }) => {
  await open(page, "/me");
  await link(page, "/me");
  await expect(page.getByRole("region", { name: "Your passkeys" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Add a passkey" })).toHaveCount(0);
});
