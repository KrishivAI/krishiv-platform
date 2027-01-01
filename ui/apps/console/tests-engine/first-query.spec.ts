// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A new install in the browser, from its setup link to a query's rows. Every answer comes from platformd and the
// engine, so this is where a page and the API it calls are seen to agree.
import { expect, test } from "@playwright/test";

const PASSWORD = "a long enough passphrase 1";
// The home page greets by the time of day.
const GREETING = /^Good (morning|afternoon|evening), Asha$/;

test("the first person sets up, signs in again and runs a query", async ({ page, context }) => {
  // The browser's own test authenticator: it makes real keys and signs platformd's real challenges.
  const cdp = await context.newCDPSession(page);
  await cdp.send("WebAuthn.enable");
  await cdp.send("WebAuthn.addVirtualAuthenticator", {
    options: {
      protocol: "ctap2",
      transport: "internal",
      hasResidentKey: true,
      hasUserVerification: true,
      isUserVerified: true,
      automaticPresenceSimulation: true,
    },
  });

  await page.goto(new URL(process.env.KRISHIV_E2E_SETUP_LINK ?? "").pathname);
  await page.getByLabel("Organization name").fill("Acme Data");
  await page.getByLabel("Your name").fill("Asha Rao");
  await page.getByLabel("Email").fill("asha@example.com");
  await page.getByLabel("Password").fill(PASSWORD);
  await page.getByRole("button", { name: "Continue" }).click();
  await page.getByRole("button", { name: "Add passkey" }).click();
  await expect(page.getByRole("list", { name: "Your recovery codes" }).getByRole("listitem")).toHaveCount(10);
  await page.getByRole("button", { name: "I have saved them, continue" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(GREETING);
  const home = new URL(page.url()).pathname;
  expect(home).toMatch(/^\/w\/[^/]+$/);

  // Without the session, the same person signs in with what they just made.
  await context.clearCookies();
  await page.goto("/login");
  await page.getByRole("button", { name: "Sign in with a passkey" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(GREETING);

  await page.goto(`${home}/sql`);
  // The page names the compute that the query will use: a link while there is one, a picker while there are more.
  await expect(page.getByRole("main").getByLabel(/^Compute: default, /)).toBeVisible();
  await page.getByRole("textbox", { name: "SQL statement" }).click();
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.insertText("SELECT id, id * 2 AS twice FROM range(3) ORDER BY id");
  const sent = page.waitForRequest((r) => r.method() === "POST" && new URL(r.url()).pathname.endsWith("/statements"));
  await page.keyboard.press("ControlOrMeta+Enter");
  expect((await sent).postDataJSON()).toMatchObject({ compute: "default" });
  const grid = page.getByRole("region", { name: "Result rows" });
  await expect(grid.getByRole("row")).toHaveCount(4, { timeout: 180_000 });
  await expect(grid.getByRole("row").nth(3).getByRole("cell").filter({ hasText: /^4$/ })).toHaveCount(1);
});
