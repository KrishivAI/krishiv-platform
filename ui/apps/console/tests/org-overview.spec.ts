// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's Overview, `/org`.
import { expect, test } from "@playwright/test";
import { OVERVIEW, stubApi } from "./stubs";

const READ = "GET /api/v1/org/overview";

test("the linked numbers and names open their pages", async ({ page }) => {
  await stubApi(page);
  await page.goto("/org");
  const main = page.getByRole("main");
  await expect(main.getByRole("heading", { level: 1 })).toHaveText("Overview");
  const people = main.getByRole("region", { name: "People" });
  await expect(people.getByRole("link", { name: "41", exact: true })).toHaveAttribute("href", "/org/people");
  await expect(people.getByRole("link", { name: "5", exact: true })).toHaveAttribute("href", "/org/teams");
  await expect(people.getByRole("link", { name: "4", exact: true })).toHaveAttribute("href", "/org/service-principals");
  await expect(people).toContainText("17");
  await expect(main.getByRole("region", { name: "Organization" })).toContainText("0.2.0");
  const signIn = main.getByRole("region", { name: "Sign-in" });
  await expect(signIn.getByRole("link")).toHaveAttribute("href", "/org/sign-in");
  await expect(signIn.getByRole("listitem").filter({ hasText: "Old Okta" })).toContainText("Off");
  await expect(main.getByRole("link", { name: "acme-staging" })).toHaveAttribute("href", /\/org\/workspaces\/ws_/);
  await main.getByRole("region", { name: "Administrators" }).getByRole("link", { name: "Asha Rao" }).click();
  await expect(page).toHaveURL(/\/org\/people\/usr_/);
});

test("says what needs attention, with a link to where it is put right", async ({ page }) => {
  await stubApi(page);
  await page.goto("/org");
  const lines = page.getByRole("region", { name: "Needs attention" }).getByRole("listitem");
  await expect(lines).toHaveCount(5);
  await expect(lines.nth(0)).toContainText("A part of the system needs a look.");
  await expect(lines.nth(0).getByRole("link", { name: "Open System health" })).toHaveAttribute("href", "/org/system");
  await expect(lines.nth(2)).toContainText("2 active people have no way to sign in.");
  await expect(lines.nth(2).getByRole("link", { name: "Open People" })).toHaveAttribute("href", "/org/people");
});

test("says so when nothing needs attention, and how many more a long list has", async ({ page }) => {
  await stubApi(page, {
    [READ]: { json: { ...OVERVIEW, attention: [], workspaces: { ...OVERVIEW.workspaces, total: 25 } } },
  });
  await page.goto("/org");
  await expect(page.getByRole("region", { name: "Needs attention" })).toContainText("Nothing needs your attention.");
  await expect(page.getByRole("region", { name: "Workspaces" })).toContainText("and 23 more");
});

test("lists two identity providers that have the same name", async ({ page }) => {
  const twins = [
    { name: "Okta", enabled: true },
    { name: "Okta", enabled: false },
  ];
  await stubApi(page, {
    [READ]: { json: { ...OVERVIEW, sign_in: { ...OVERVIEW.sign_in, oidc_providers_total: 2, oidc_providers: twins } } },
  });
  await page.goto("/org");
  const providers = page.getByRole("region", { name: "Sign-in" }).getByRole("listitem");
  await expect(providers).toHaveCount(2);
  await expect(providers.nth(1)).toContainText("Off");
});

test("lists the providers of an added sign-in method beside those of OpenID Connect", async ({ page }) => {
  const sign_in = { ...OVERVIEW.sign_in, providers_total: 3, providers: [{ name: "Acme SSO", enabled: true }] };
  await stubApi(page, { [READ]: { json: { ...OVERVIEW, sign_in } } });
  await page.goto("/org");
  const providers = page.getByRole("region", { name: "Sign-in" }).getByRole("listitem");
  await expect(providers).toHaveText(["Acme Entra ID", /Old Okta/, "Acme SSO", "and 2 more"]);
});

test("says how many more identity providers there are", async ({ page }) => {
  await stubApi(page, {
    [READ]: { json: { ...OVERVIEW, sign_in: { ...OVERVIEW.sign_in, oidc_providers_total: 23 } } },
  });
  await page.goto("/org");
  const more = 23 - OVERVIEW.sign_in.oidc_providers.length;
  await expect(page.getByRole("region", { name: "Sign-in" })).toContainText(`and ${more} more`);
});

test("a read that fails offers another try", async ({ page }) => {
  await stubApi(page, { [READ]: { status: 400, json: { error: { code: "bad", message: "No.", request_id: "r" } } } });
  await page.goto("/org");
  await expect(page.getByRole("main").getByRole("button", { name: /again|retry/i })).toBeVisible();
});
