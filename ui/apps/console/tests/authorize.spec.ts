// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Consent for an MCP client: what it asks for, Allow and Deny with the request unchanged, nothing decided on load,
// a refused request, and a signed-out person who comes back after sign-in.
import { expect, test, type Page } from "@playwright/test";
import { answerWith, bodyOf, ERROR } from "./auth-helpers";
import { stubApi } from "./stubs";

const CONSENT = "/api/v1/me/client-consent";
const REQUEST = {
  response_type: "code",
  client_id: "c1",
  redirect_uri: "http://127.0.0.1:43117/callback",
  code_challenge: "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
  code_challenge_method: "S256",
  resource: "https://krishiv.example/w/acme/mcp",
  state: "a&b=c d",
};
const ADDRESS = `/authorize?${new URLSearchParams(REQUEST)}`;

/** Answers the client's own address, which no server listens on here. */
async function client(page: Page): Promise<void> {
  await page.route("http://127.0.0.1:43117/**", (route) =>
    route.fulfill({ contentType: "text/html", body: "<h1>Back in the program</h1>" }),
  );
}

test("says who asks, for which workspace and where the answer goes, and decides nothing on load", async ({ page }) => {
  const stubs = await stubApi(page);
  const [asked] = await Promise.all([
    page.waitForRequest((r) => new URL(r.url()).pathname === CONSENT),
    page.goto(ADDRESS),
  ]);
  expect(Object.fromEntries(new URL(asked.url()).searchParams)).toEqual(REQUEST);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Let a program use a workspace as you?");
  await expect(page.getByText("Signed in as Asha Rao")).toBeVisible();
  await expect(page.getByText("Desk assistant")).toBeVisible();
  await expect(page.getByText("Not verified")).toBeVisible();
  await expect(page.getByText("Acme analytics")).toBeVisible();
  await expect(page.getByText("http://127.0.0.1:43117/callback")).toBeVisible();
  expect(stubs.sent.some((s) => s.path === CONSENT && s.method !== "GET")).toBe(false);
});

test("Allow sends the request unchanged and goes to the program", async ({ page }) => {
  await stubApi(page);
  await client(page);
  await answerWith(page, "POST", CONSENT, { json: { redirect_to: "http://127.0.0.1:43117/callback?code=x1" } });
  await page.goto(ADDRESS);
  const allow = page.getByRole("button", { name: "Allow", exact: true });
  await expect(allow).toBeVisible();
  expect(await bodyOf(page, CONSENT, () => allow.click())).toEqual({ request: REQUEST, allow: true });
  await expect(page).toHaveURL("http://127.0.0.1:43117/callback?code=x1");
});

test("Deny tells the program so", async ({ page }) => {
  await stubApi(page);
  await client(page);
  const denied = "http://127.0.0.1:43117/callback?error=access_denied";
  await answerWith(page, "POST", CONSENT, { json: { redirect_to: denied } });
  await page.goto(ADDRESS);
  const deny = page.getByRole("button", { name: "Deny", exact: true });
  await expect(deny).toBeVisible();
  expect(await bodyOf(page, CONSENT, () => deny.click())).toEqual({ request: REQUEST, allow: false });
  await expect(page).toHaveURL(denied);
});

test("a workspace the person is no member of offers no choice", async ({ page }) => {
  await stubApi(page, { [`GET ${CONSENT}`]: { status: 404, json: ERROR("not_found") } });
  await page.goto(ADDRESS);
  await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
  await expect(page.getByText("Looking up the request…")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Allow", exact: true })).toHaveCount(0);
});

test("a refused answer stays on the page", async ({ page }) => {
  await stubApi(page);
  await answerWith(page, "POST", CONSENT, { status: 403, json: ERROR("session_required") });
  await page.goto(ADDRESS);
  await page.getByRole("button", { name: "Allow", exact: true }).click();
  await expect(page.getByRole("alert")).toBeVisible();
  await expect(page).toHaveURL(/\/authorize\?/);
});

test("signed out, sign-in comes back to the same request", async ({ page }) => {
  await stubApi(page, {
    "GET /api/v1/me": { status: 401, json: ERROR("unauthenticated") },
    [`GET ${CONSENT}`]: { status: 401, json: ERROR("unauthenticated") },
  });
  await page.goto(ADDRESS);
  await expect(page).toHaveURL(/\/login\?next=/);
  expect(new URL(page.url()).searchParams.get("next")).toBe(ADDRESS);
});
