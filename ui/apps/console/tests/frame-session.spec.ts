// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The frame when a session ends: sign-out, a 401, and a restricted session's 403.
import { expect, test } from "@playwright/test";
import { answerWith, CHALLENGE, ENROLLED, standInPasskey } from "./auth-helpers";
import { editPage, SALES_PAGE } from "./dashboards-stubs";
import { NOW, type Overrides, stubApi } from "./stubs";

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

for (const [what, path, field, overrides] of [
  ["a dashboard", `${SALES_PAGE}/edit`, "Title", editPage()],
  ["a pipeline", "/w/acme/pipelines/pl_orders/edit", "Text of sql/orders.sql", {}],
] as const) {
  test(`signing out of ${what} with unsaved changes: nothing changes meanwhile, and the browser does not ask again`, async ({
    page,
  }) => {
    await page.clock.setFixedTime(new Date(NOW));
    const stubs = await stubApi(page, overrides);
    const asked: string[] = [];
    page.on("dialog", (d) => {
      asked.push(d.type());
      // The browser's own question is answered with Stay.
      void (d.type() === "confirm" ? d.accept() : d.dismiss());
    });
    let answers: ((status: number) => void)[] = [];
    await page.route("**/api/v1/auth/sign-out", async (route) => {
      const status = await new Promise<number>((r) => answers.push(r));
      await route.fulfill({ status, json: { error: { code: "internal", message: "failed" } } });
    });
    await page.goto(path);
    await stubs.settled();
    if (what === "a pipeline")
      await page.getByRole("region", { name: "Files", exact: true }).getByText("orders.sql").click();
    const text = page.getByRole("textbox", { name: field, exact: true });
    await text.click();
    await page.keyboard.press("Control+End");
    await page.keyboard.type("half done");
    const signOut = async () => {
      const item = page.getByRole("menuitem", { name: "Sign out", exact: true });
      if (!(await item.isVisible())) await page.getByRole("button", { name: /^Signed in as Asha Rao/ }).click();
      await item.click();
      await expect.poll(() => answers.length).toBe(1);
    };
    await signOut();
    expect(asked).toEqual(["confirm"]);
    // The page waits for the answer: neither the keys nor the pointer reach it.
    const box = await page.locator("main").boundingBox();
    await page.mouse.click((box?.x ?? 0) + (box?.width ?? 0) / 2, (box?.y ?? 0) + (box?.height ?? 0) / 2);
    await page.keyboard.type("lost");
    await page.keyboard.press("Control+z");
    answers.pop()?.(500);
    // Still signed in: the page is as it was, and can be changed again.
    await expect(page.getByRole("alert")).toContainText("Sign-out did not finish");
    const read = async () => (what === "a dashboard" ? await text.inputValue() : await text.innerText());
    expect(await read()).toContain("half done");
    expect(await read()).not.toContain("lost");
    await page.keyboard.press("Escape");
    await text.click();
    await page.keyboard.press("Control+End");
    await page.keyboard.type(" again");
    await expect.poll(read).toContain("half done again");
    answers = [];
    await signOut();
    answers.pop()?.(401);
    await expect(page).toHaveURL(/\/login$/);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Sign in");
    expect(asked).toEqual(["confirm", "confirm"]);
  });
}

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

test("a 401 of someone who was in goes to /login with the page as next, which says so", async ({ page }) => {
  await stubApi(page, {
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
      status: 401,
      json: { error: { code: "KRISHIV_UNAUTHENTICATED", message: "signed out", support_id: "s-401" } },
    },
  });
  await page.goto("/w/acme?tab=x");
  await expect(page).toHaveURL(/\/login\?next=%2Fw%2Facme%3Ftab%3Dx&session=out$/);
  await expect(page.getByRole("status")).toContainText("You were signed out");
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
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Add a second step");
  // Enrolled, the session is full: the workspaces answer again.
  delete restricted["GET /api/v1/org/workspaces"];
  await page.getByRole("button", { name: /^Passkey/ }).click();
  await page.getByRole("button", { name: "I have saved them, continue" }).click();
  await expect(page).toHaveURL(/\/w\/acme\?tab=x$/);
});

/**
 * Opens /w/acme, then a release replaces the files: every page chunk it has not loaded answers 404. With
 * `fixed`, the new files are there once the page loads from the server again (a real release); without, they
 * stay missing.
 */
