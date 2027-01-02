// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The session ends while a new query is not saved: the SQL page says so first when signing in would lose the text.
import { expect, test, type Page } from "@playwright/test";
import { statements, typeSql } from "./sql-page";
import { ME, stubApi } from "./stubs";

const OUT = { status: 401, json: { error: { code: "KRISHIV_UNAUTHENTICATED", message: "x" } } };
const OKTA = [{ id: "okta", name: "Okta" }];
const TEXT = "SELECT 'not in a file'";

const windowOf = (page: Page) => page.getByRole("dialog", { name: "You were signed out" });
const editor = (page: Page) => page.getByRole("textbox", { name: "SQL statement" });

/** Opens a new query with `text`, then ends the session and lets the page find out. */
async function endSession(page: Page, methods: object, text = TEXT) {
  const answers: NonNullable<Parameters<typeof stubApi>[1]> = {
    "GET /api/v1/auth/methods": { json: methods },
    "POST /api/v1/auth/password": { json: { state: "signed_in" } },
  };
  const stubs = await stubApi(page, answers);
  await statements(page, {});
  await page.goto("/w/acme/sql");
  await expect(editor(page)).toBeVisible();
  // A read of `me` still on its way would be taken for the one the page sends when it is shown again.
  await stubs.idle();
  if (text) await typeSql(page, text);
  answers["GET /api/v1/me"] = OUT;
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  return { answers };
}

async function signIn(page: Page) {
  await page.getByLabel("Email").fill("someone@example.test");
  await page.getByLabel("Password", { exact: true }).fill("a long pass phrase");
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
}

test("with a password only, sign-in opens without a question and the text is still there after it", async ({
  page,
}) => {
  const { answers } = await endSession(page, { password: true, passkey: false, oidc: [] });
  await expect(page).toHaveURL(/\/login\?next=/);
  await expect(windowOf(page)).toHaveCount(0);
  answers["GET /api/v1/me"] = { json: ME };
  await signIn(page);
  await expect(page).toHaveURL(/\/w\/acme\/sql/);
  await expect(editor(page)).toContainText("not in a file");
});

test("with a provider only, the window says the text is lost, copies it, and stays until Sign in", async ({
  page,
  context,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await endSession(page, { password: false, passkey: false, oidc: OKTA });
  const out = windowOf(page);
  await expect(out).toContainText("It is lost when you sign in, so copy it first.");
  await expect(out.getByRole("button", { name: "Copy the query" })).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(out.getByRole("status")).toHaveText("Copied.");
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(TEXT);
  await out.getByRole("button", { name: "Sign in" }).click();
  await expect(page).toHaveURL(/\/login\?next=/);
  // The window said it: the browser does not ask once more when the provider's page opens.
  const asked: string[] = [];
  page.on("dialog", (d) => {
    asked.push(d.type());
    void d.accept();
  });
  await page.goto("about:blank");
  expect(asked).toEqual([]);
});

test("with both ways it may be lost; after a password sign-in the text is there, and closing the tab asks again", async ({
  page,
}) => {
  const { answers } = await endSession(page, { password: true, passkey: false, oidc: OKTA });
  await expect(windowOf(page)).toContainText("It may be lost when you sign in, so copy it first.");
  await windowOf(page).getByRole("button", { name: "Sign in" }).click();
  answers["GET /api/v1/me"] = { json: ME };
  await signIn(page);
  await expect(editor(page)).toContainText("not in a file");
  const asked: string[] = [];
  page.on("dialog", (d) => {
    asked.push(d.type());
    void d.dismiss();
  });
  await page.close({ runBeforeUnload: true });
  await expect.poll(() => asked).toEqual(["beforeunload"]);
});

test("closing the window keeps the text, and the next Run shows the window again", async ({ page }) => {
  await endSession(page, { password: false, passkey: false, oidc: OKTA });
  await expect(windowOf(page)).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(windowOf(page)).toHaveCount(0);
  await expect(editor(page)).toContainText("not in a file");
  await page.route("**/statements", (route) => route.fulfill(OUT));
  await editor(page).click();
  await page.keyboard.press("Control+Enter");
  await expect(windowOf(page)).toBeVisible();
});

test("when the ways to sign in cannot be read, the window shows; a copy that fails says so", async ({ page }) => {
  await page.addInitScript(() => {
    Object.defineProperty(navigator, "clipboard", { value: { writeText: () => Promise.reject(new Error("no")) } });
  });
  const answers: NonNullable<Parameters<typeof stubApi>[1]> = {
    "GET /api/v1/auth/methods": { status: 503, json: { error: { code: "unavailable", message: "x" } } },
  };
  await stubApi(page, answers);
  await statements(page, {});
  await page.goto("/w/acme/sql");
  await typeSql(page, TEXT);
  answers["GET /api/v1/me"] = OUT;
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await windowOf(page).getByRole("button", { name: "Copy the query" }).click();
  await expect(windowOf(page).getByRole("status")).toContainText("Copying did not work.");
});

test("a new query without text of the person's own asks nothing", async ({ page }) => {
  await endSession(page, { password: false, passkey: false, oidc: OKTA }, "");
  await expect(page).toHaveURL(/\/login/);
  await expect(windowOf(page)).toHaveCount(0);
});
