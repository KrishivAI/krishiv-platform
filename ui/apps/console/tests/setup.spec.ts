// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// First start on the API's shapes: when the link expires (a local day and time, never the host or the build), one form and one call
// (`auth/setup`: code, organization, name, email, password; it answers a restricted `SignIn`), the chosen second step enrolled
// right after (`me/credentials/passkey:begin|finish`), the recovery codes, then Home; a short password is caught before the
// call; a field the server refuses (`400`, `details[].field`) has its sentence under it and takes focus; a used or expired
// link offers sign-in and the command.
import { expect, test } from "@playwright/test";
import { answerWith, CHALLENGE, ENROLLED, ERROR, standInPasskey, TOTP } from "./auth-helpers";
import { AUTH_METHODS, setupLink, stubApi } from "./stubs";

const LINK_PATH = "/api/v1/auth/setup/c0de";

/** The next answer to the page's read of its link. */
function linkRead(page: import("@playwright/test").Page) {
  return page.waitForResponse((r) => new URL(r.url()).pathname === LINK_PATH && r.request().method() === "GET");
}

/** Opens the setup page and waits for its link's answer, so a slow runner cannot catch it still loading (the
 * assertions' limits are unchanged). */
async function open(page: import("@playwright/test").Page) {
  const read = linkRead(page);
  await page.goto("/setup/c0de");
  await read;
}

async function fill(page: import("@playwright/test").Page, password: string) {
  await page.getByLabel("Organization name", { exact: true }).fill("Acme Data");
  await page.getByLabel("Your name").fill("Asha Rao");
  await page.getByLabel("Email").fill("asha@example.com");
  await page.getByLabel("Password", { exact: true }).fill(password);
}

const NOW = "2026-12-07T14:00:00Z";
const LINK = (expires_at: string) => ({ json: { ...setupLink(), expires_at } });

test("says when the link expires as a local day and time with its zone, never the host or the build", async ({
  page,
}) => {
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page, { "GET /api/v1/auth/setup/c0de": LINK("2026-12-07T14:36:00Z") });
  await open(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Set up Krishiv");
  await expect(
    page.getByText(/^This setup link can be used once and expires at Dec 7, 2026, 2:36\sPM UTC\.$/),
  ).toBeVisible();
  const main = page.locator("main");
  await expect(main).not.toContainText("krishiv.internal.example.com");
  await expect(main).not.toContainText("0.1.0");
  await expect(main).not.toContainText("minutes");
  // The account chooses its second step; the passkey is the default.
  await expect(page.getByRole("radio")).toHaveCount(2);
  await expect(page.getByLabel("Passkey on this device (recommended)")).toBeChecked();
  await expect(page.getByLabel("One-time code from an authenticator app")).toBeVisible();
  await expect(main).toContainText("You also get ten recovery codes to keep somewhere safe.");
});

test("under five minutes left the link simply expires soon", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page, { "GET /api/v1/auth/setup/c0de": LINK("2026-12-07T14:03:30Z") });
  await open(page);
  await expect(page.getByText("This setup link can be used once and expires soon.", { exact: true })).toBeVisible();
});

test("four and a half minutes left is soon; exactly five is still a time", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page, { "GET /api/v1/auth/setup/c0de": LINK("2026-12-07T14:04:30Z") });
  await open(page);
  await expect(page.getByText("This setup link can be used once and expires soon.", { exact: true })).toBeVisible();
  await stubApi(page, { "GET /api/v1/auth/setup/c0de": LINK("2026-12-07T14:05:00Z") });
  await page.reload();
  await expect(
    page.getByText(/^This setup link can be used once and expires at Dec 7, 2026, 2:05\sPM UTC\.$/),
  ).toBeVisible();
});

test("an open page turns to soon, then keeps the typed form under the ended link, as time passes", async ({ page }) => {
  await page.clock.install({ time: new Date(NOW) });
  await stubApi(page, { "GET /api/v1/auth/setup/c0de": LINK("2026-12-07T14:06:00Z") });
  await open(page);
  await expect(
    page.getByText(/^This setup link can be used once and expires at Dec 7, 2026, 2:06\sPM UTC\.$/),
  ).toBeVisible();
  await page.clock.runFor("01:30");
  await expect(page.getByText("This setup link can be used once and expires soon.", { exact: true })).toBeVisible();
  await page.getByLabel("Organization name", { exact: true }).fill("Acme");
  await page.clock.runFor("05:00");
  const alert = page.getByRole("alert");
  await expect(alert).toContainText("This link was used or has expired");
  await expect(alert).toContainText("“krishiv admin init”");
  // What was typed stays; the form cannot be sent.
  await expect(page.getByLabel("Organization name", { exact: true })).toHaveValue("Acme");
  await expect(page.getByRole("button", { name: "Continue" })).toBeDisabled();
  await expect(page.getByText("This setup link can be used once", { exact: false })).toHaveCount(0);
});

test("a page loaded with an ended link shows the ended link, not the form", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page, { "GET /api/v1/auth/setup/c0de": LINK("2026-12-07T13:59:00Z") });
  await open(page);
  await expect(page.getByRole("alert")).toContainText("This link was used or has expired");
  await expect(page.getByRole("button", { name: "Continue" })).toHaveCount(0);
  await expect(page.getByRole("link", { name: "Sign in" })).toBeVisible();
});

test("a link that lasts past today names its day", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page, { "GET /api/v1/auth/setup/c0de": LINK("2026-12-08T09:00:00Z") });
  await open(page);
  await expect(
    page.getByText(/^This setup link can be used once and expires at Dec 8, 2026, 9:00\sAM UTC\.$/),
  ).toBeVisible();
});

test("one call makes the first person, then a passkey and Home, each page naming its step", async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem("krishiv.setupShown", "ws_01jde6x3rgf8xsrbaebxn7q37a"));
  await standInPasskey(page);
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/setup", { json: { state: "enrol" } });
  await answerWith(page, "POST", "/api/v1/me/credentials/passkey:begin", {
    json: CHALLENGE({
      challenge: "Y2hhbGxlbmdl",
      rp: { name: "Krishiv" },
      user: { id: "dS0x", name: "asha@example.com", displayName: "Asha Rao" },
      pubKeyCredParams: [{ type: "public-key", alg: -7 }],
    }),
  });
  await answerWith(page, "POST", "/api/v1/me/credentials/passkey:finish", { status: 201, json: ENROLLED("passkey") });
  await open(page);
  const step = page.locator(".auth-step");
  await expect(step).toHaveText("Step 1 of 3: your account");
  await fill(page, "a long enough password");
  const [setup] = await Promise.all([
    page.waitForRequest((r) => r.url().endsWith("/api/v1/auth/setup")),
    page.getByRole("button", { name: "Continue" }).click(),
  ]);
  // The passkey prompt needs a click of its own (a browser asks for a fresh user gesture).
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Set up two-step sign-in");
  await expect(step).toHaveText("Step 2 of 3: two-step sign-in");
  await expect(page.locator("main")).toContainText(
    "Add a second step to protect your account. You use it each time you sign in.",
  );
  const [finish] = await Promise.all([
    page.waitForRequest((r) => r.url().endsWith("/api/v1/me/credentials/passkey:finish")),
    page.getByRole("button", { name: "Add passkey" }).click(),
  ]);
  expect(setup.postDataJSON()).toEqual({
    code: "c0de",
    organization: "Acme Data",
    name: "Asha Rao",
    email: "asha@example.com",
    password: "a long enough password",
  });
  expect(finish.postDataJSON()).toEqual({
    challenge_id: "ch-passkey",
    credential: { id: "new-passkey", type: "public-key" },
  });
  // The server's ten codes are shown once.
  await expect(step).toHaveText("Step 3 of 3: recovery codes");
  await page.getByRole("button", { name: "I have saved them, continue" }).click();
  await expect(page).toHaveURL(/\/w\/acme$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(/^Good (morning|afternoon|evening), Asha$/);
  // What the old install's sign-in left here is forgotten: Home may open the setup page again.
  expect(await page.evaluate(() => localStorage.getItem("krishiv.setupShown"))).toBeNull();
});

test("a password under 8 characters is caught before the call", async ({ page }) => {
  const stubs = await stubApi(page);
  await open(page);
  await fill(page, "short");
  await page.getByRole("button", { name: "Continue" }).click();
  await expect(page.getByText("Use 8 characters or more.", { exact: true })).toBeVisible();
  await expect(page.getByLabel("Password", { exact: true })).toHaveAttribute("aria-invalid", "true");
  expect(stubs.sent.some((s) => s.path === "/api/v1/auth/setup")).toBe(false);
});

test("a password over the server's 1,024 bytes is caught before the call", async ({ page }) => {
  const stubs = await stubApi(page);
  await open(page);
  await fill(page, "a".repeat(1025));
  await page.getByRole("button", { name: "Continue" }).click();
  await expect(page.getByLabel("Password", { exact: true })).toHaveAccessibleDescription(
    "8 characters or more. Use a shorter password.",
  );
  await expect(page.getByLabel("Password", { exact: true })).toHaveAttribute("aria-invalid", "true");
  expect(stubs.sent.some((s) => s.path === "/api/v1/auth/setup")).toBe(false);
});

// setup.rs's refusals, one per field of the form: the server's `field` picks where the sentence goes.
const REFUSALS = [
  {
    field: "organization",
    label: "Organization name",
    text: "Your company or team, as people in Krishiv will see it. Enter your organization's name.",
  },
  { field: "name", label: "Your name", text: "Enter your name." },
  { field: "email", label: "Email", text: "Enter an email address, such as you@example.com." },
  { field: "password", label: "Password", text: "8 characters or more. Use a password of 8 characters or more." },
] as const;

for (const { field, label, text } of REFUSALS) {
  test(`a refused ${field} has its sentence under it and takes focus`, async ({ page }) => {
    await stubApi(page);
    await answerWith(page, "POST", "/api/v1/auth/setup", {
      status: 400,
      json: ERROR("invalid_request", [{ field, problem: "is refused" }]),
    });
    await open(page);
    await fill(page, "a long enough password");
    await page.getByRole("button", { name: "Continue" }).click();
    const input = page.getByLabel(label, { exact: true });
    await expect(input).toHaveAttribute("aria-invalid", "true");
    await expect(input).toHaveAccessibleDescription(text);
    await expect(input).toBeFocused();
    // The field's sentence replaces the form's: no sentence under the form.
    await expect(page.getByText("This setup link did not work.")).toHaveCount(0);
    await expect(page.locator('[aria-invalid="true"]')).toHaveCount(1);
  });
}

test("a 400 that names no field of the form says the link did not work and how to get a new one", async ({ page }) => {
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/setup", {
    status: 400,
    json: ERROR("invalid_request", [{ field: "code", problem: "is refused" }]),
  });
  await open(page);
  await fill(page, "a long enough password");
  await page.getByRole("button", { name: "Continue" }).click();
  await expect(page.getByRole("alert")).toHaveText(
    "This setup link did not work. Run “krishiv admin init” on the server for a new link.",
  );
  await expect(page.locator('[aria-invalid="true"]')).toHaveCount(0);
});

test("sending an empty form names every empty field under it, focuses the first and makes no call", async ({
  page,
}) => {
  await stubApi(page);
  let sent = false;
  page.on("request", (r) => {
    if (r.method() === "POST" && r.url().endsWith("/api/v1/auth/setup")) sent = true;
  });
  await open(page);
  await page.getByLabel("Your name").fill("Asha Rao");
  await page.getByRole("button", { name: "Continue" }).click();
  await expect(page.getByLabel("Organization name", { exact: true })).toHaveAccessibleDescription(
    /Enter your organization's name\.$/,
  );
  await expect(page.getByLabel("Email")).toHaveAccessibleDescription("Enter your email address.");
  await expect(page.getByLabel("Password", { exact: true })).toHaveAccessibleDescription(
    "8 characters or more. Use 8 characters or more.",
  );
  await expect(page.getByLabel("Your name")).not.toHaveAttribute("aria-invalid");
  await expect(page.locator('[aria-invalid="true"]')).toHaveCount(3);
  await expect(page.getByLabel("Organization name", { exact: true })).toBeFocused();
  // A field filled in loses its sentence.
  await page.getByLabel("Organization name", { exact: true }).fill("Acme Data");
  await expect(page.locator('[aria-invalid="true"]')).toHaveCount(2);
  expect(sent).toBe(false);
});

test("a name the server refuses as too long names the limit", async ({ page }) => {
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/setup", {
    status: 400,
    json: ERROR("invalid_request", [{ field: "organization", problem: "is too long" }]),
  });
  await open(page);
  await fill(page, "a long enough password");
  await page.getByLabel("Organization name", { exact: true }).fill("A".repeat(256));
  await page.getByRole("button", { name: "Continue" }).click();
  await expect(page.getByLabel("Organization name", { exact: true })).toHaveAccessibleDescription(
    /Use an organization name of 255 characters or fewer\.$/,
  );
});

test("a refusal holds only while the field has the value that was sent", async ({ page }) => {
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/setup", {
    status: 400,
    json: ERROR("invalid_request", [{ field: "organization", problem: "is too long" }]),
  });
  await open(page);
  await fill(page, "a long enough password");
  const org = page.getByLabel("Organization name", { exact: true });
  await org.fill("A".repeat(256));
  await page.getByRole("button", { name: "Continue" }).click();
  await expect(org).toHaveAccessibleDescription(/Use an organization name of 255 characters or fewer\.$/);
  // A new value is not the refused one: no sentence, and not "Enter your organization's name." either.
  await org.fill("Acme");
  await expect(org).not.toHaveAttribute("aria-invalid");
  await expect(page.locator('[aria-invalid="true"]')).toHaveCount(0);
  // The refused value again: its sentence again.
  await org.fill("A".repeat(256));
  await expect(org).toHaveAccessibleDescription(/Use an organization name of 255 characters or fewer\.$/);
});

test("on a phone the organization's name is the form's first field, in view and required", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await stubApi(page);
  await open(page);
  const organization = page.getByLabel("Organization name", { exact: true });
  await expect(organization).toBeInViewport();
  await expect(organization).toHaveAttribute("required", "");
  await expect(page.locator("form input").first()).toHaveId("organization");
});

test("a used or expired link offers sign-in and names the command", async ({ page }) => {
  await stubApi(page, { "GET /api/v1/auth/setup/c0de": { status: 404, json: ERROR("not_found") } });
  await open(page);
  const alert = page.getByRole("alert");
  await expect(alert).toContainText("This link was used or has expired");
  await expect(alert).toContainText(
    "If you already set up Krishiv with this link, sign in. If not, create a new setup link on the server with the command “krishiv admin init”.",
  );
  await expect(page.getByRole("button", { name: "Continue" })).toHaveCount(0);
  await page.getByRole("link", { name: "Sign in" }).click();
  await expect(page).toHaveURL(/\/login$/);
});

test("a finished setup, reloaded, offers sign-in instead of the form", async ({ page }) => {
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/setup", { json: { state: "signed_in" } });
  await open(page);
  await fill(page, "a long enough password");
  await page.getByRole("button", { name: "Continue" }).click();
  await expect(page).toHaveURL(/\/w\/acme$/);
  await answerWith(page, "GET", "/api/v1/auth/setup/c0de", { status: 404, json: ERROR("not_found") });
  await open(page);
  await expect(page.getByText("This link was used or has expired")).toBeVisible();
  await expect(page.getByRole("link", { name: "Sign in" })).toBeVisible();
});

test("a link found gone when the page regains focus keeps the typed form, closed", async ({ page }) => {
  await page.clock.install({ time: new Date(NOW) });
  await stubApi(page, { "GET /api/v1/auth/setup/c0de": LINK("2026-12-07T15:00:00Z") });
  await open(page);
  await page.getByLabel("Organization name", { exact: true }).fill("Acme");
  await answerWith(page, "GET", "/api/v1/auth/setup/c0de", { status: 404, json: ERROR("not_found") });
  // Past the query's 30 s staleTime, a return to the tab refetches the link.
  await page.clock.runFor("00:31");
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  const alert = page.getByRole("alert");
  await expect(alert).toContainText("This link was used or has expired");
  await expect(alert).toContainText("“krishiv admin init”");
  await expect(page.getByLabel("Organization name", { exact: true })).toHaveValue("Acme");
  await expect(page.getByRole("button", { name: "Continue" })).toBeDisabled();
});

test("a link used meanwhile in another tab turns into the used-link state", async ({ page }) => {
  await stubApi(page);
  await open(page);
  await expect(page.getByLabel("Your name")).toBeVisible();
  await answerWith(page, "GET", "/api/v1/auth/setup/c0de", { status: 404, json: ERROR("not_found") });
  await fill(page, "a long enough password");
  // The refused call makes the page read its link again; its answer turns the form into the used-link state.
  const reread = linkRead(page);
  await page.getByRole("button", { name: "Continue" }).click();
  await reread;
  await expect(page.getByText("This link was used or has expired")).toBeVisible();
});

test("a send answered 404 shows the used-link page even when the refetch after it fails", async ({ page }) => {
  await stubApi(page);
  await open(page);
  await expect(page.getByLabel("Your name")).toBeVisible();
  await answerWith(page, "GET", "/api/v1/auth/setup/c0de", { status: 500, json: ERROR("internal") });
  await answerWith(page, "POST", "/api/v1/auth/setup", { status: 404, json: ERROR("not_found") });
  // The refetch after the send fails three times (two retries, 1 s and 2 s apart) before the query holds the error.
  let failed = 0;
  page.on("requestfinished", (request) => {
    if (request.method() === "GET" && new URL(request.url()).pathname === "/api/v1/auth/setup/c0de") failed += 1;
  });
  await fill(page, "a long enough password");
  await page.getByRole("button", { name: "Continue" }).click();
  await expect(page.getByText("This link was used or has expired")).toBeVisible();
  await expect.poll(() => failed, { timeout: 10_000 }).toBe(3);
  // Let the query's notify batch (a timer) and the page's update run before looking again.
  await page.evaluate(() => new Promise((done) => setTimeout(() => requestAnimationFrame(() => done(null)), 0)));
  await expect(page.getByText("This link was used or has expired")).toBeVisible();
  await expect(page.getByRole("link", { name: "Sign in" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Try again" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Continue" })).toHaveCount(0);
});

test("a session that ends before the second step goes to sign in, which says to sign in again", async ({ page }) => {
  await stubApi(page);
  await answerWith(page, "POST", "/api/v1/auth/setup", { json: { state: "enrol" } });
  await answerWith(page, "POST", "/api/v1/me/credentials/passkey:begin", {
    status: 401,
    json: ERROR("unauthenticated"),
  });
  await open(page);
  await fill(page, "a long enough password");
  await page.getByRole("button", { name: "Continue" }).click();
  await page.getByRole("button", { name: "Add passkey" }).click();
  await expect(page).toHaveURL(/\/login\?session=ended$/);
  await expect(page.getByRole("status")).toHaveText(
    "You did not finish adding a second step. Sign in again to finish it.",
  );
});

test("a link for something else says the page takes only a setup or recovery link, without naming the link's kind", async ({
  page,
}) => {
  await stubApi(page, { "GET /api/v1/auth/setup/c0de": { json: { ...setupLink(), kind: "invite" } } });
  await open(page);
  await expect(page.getByRole("alert")).toHaveText(
    "This page takes only a setup or recovery link, and this link is for something else. To set up Krishiv, create a setup link on the server with the command “krishiv admin init”.",
  );
  await expect(page.locator("main")).not.toContainText("invite");
  await expect(page.getByRole("button", { name: "Continue" })).toHaveCount(0);
});

// A recovery link (`krishiv admin init --recover`): one more organization admin, the way back in after a lost passkey.
const RECOVER = { json: { ...setupLink(), kind: "recover", expires_at: "2026-12-07T14:36:00Z" } };

test("a recovery link opens the form without the organization, then a passkey and Home", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  await standInPasskey(page);
  await stubApi(page, { "GET /api/v1/auth/setup/c0de": RECOVER });
  await answerWith(page, "POST", "/api/v1/auth/setup", { json: { state: "enrol" } });
  await answerWith(page, "POST", "/api/v1/me/credentials/passkey:begin", {
    json: CHALLENGE({
      challenge: "Y2hhbGxlbmdl",
      rp: { name: "Krishiv" },
      user: { id: "dS0y", name: "asha.again@example.com", displayName: "Asha Rao" },
      pubKeyCredParams: [{ type: "public-key", alg: -7 }],
    }),
  });
  await answerWith(page, "POST", "/api/v1/me/credentials/passkey:finish", { status: 201, json: ENROLLED("passkey") });
  await open(page);
  await expect(page).toHaveTitle(/^Get back into Krishiv · /);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Get back into Krishiv");
  await expect(page.getByText("This recovery link adds one more admin to your organization.")).toBeVisible();
  await expect(
    page.getByText(/^This recovery link can be used once and expires at Dec 7, 2026, 2:36\sPM UTC\.$/),
  ).toBeVisible();
  await expect(page.getByLabel("Organization name", { exact: true })).toHaveCount(0);

  await page.getByLabel("Your name").fill("Asha Rao");
  await page.getByLabel("Email").fill("asha.again@example.com");
  await page.getByLabel("Password", { exact: true }).fill("a long enough password");
  const [setup] = await Promise.all([
    page.waitForRequest((r) => r.url().endsWith("/api/v1/auth/setup")),
    page.getByRole("button", { name: "Continue" }).click(),
  ]);
  // The server refuses an organization on a recovery link: none is sent.
  expect(setup.postDataJSON()).toEqual({
    code: "c0de",
    name: "Asha Rao",
    email: "asha.again@example.com",
    password: "a long enough password",
  });
  await expect(page.locator(".auth-step")).toHaveText("Step 2 of 3: two-step sign-in");
  await page.getByRole("button", { name: "Add passkey" }).click();
  await page.getByRole("button", { name: "I have saved them, continue" }).click();
  await expect(page).toHaveURL(/\/w\/acme$/);
});

test("a recovery link with an address someone has says so, and a used one names the recover command", async ({
  page,
}) => {
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page, { "GET /api/v1/auth/setup/c0de": RECOVER });
  await answerWith(
    page,
    "POST",
    "/api/v1/auth/setup",
    {
      status: 409,
      json: {
        error: {
          code: "conflict",
          message: "Someone already uses this email address.",
          hint: "Sign in with it, or use another address.",
          support_id: "stub-409",
        },
      },
    },
    { status: 404, json: ERROR("not_found") },
  );
  await open(page);
  await page.getByLabel("Your name").fill("Asha Rao");
  await page.getByLabel("Email").fill("asha@example.com");
  await page.getByLabel("Password", { exact: true }).fill("a long enough password");
  await page.getByRole("button", { name: "Continue" }).click();
  await expect(page.getByRole("alert")).toHaveText(
    "Someone in Krishiv already has this email address (the account you lost counts too): use another one. If that is not it, run “krishiv admin init --recover” on the server for a new link.",
  );

  await answerWith(page, "POST", "/api/v1/auth/setup", { status: 404, json: ERROR("not_found") });
  await page.getByLabel("Email").fill("asha.again@example.com");
  await page.getByRole("button", { name: "Continue" }).click();
  await expect(page.getByText("This link was used or has expired")).toBeVisible();
  await expect(page.locator("main")).toContainText("“krishiv admin init --recover”");
});

test("a browser that cannot add a passkey sets up the authenticator app", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  await page.addInitScript(() => {
    // No WebAuthn in this browser.
    Object.defineProperty(window, "PublicKeyCredential", { value: undefined, configurable: true });
  });
  await stubApi(page, { "GET /api/v1/auth/setup/c0de": RECOVER });
  await answerWith(page, "POST", "/api/v1/auth/setup", { json: { state: "enrol" } });
  await answerWith(page, "POST", "/api/v1/me/credentials/totp:begin", { json: TOTP });
  await open(page);
  await expect(page.getByRole("alert")).toHaveCount(0);
  await expect(page.getByRole("radio")).toHaveCount(0);
  await page.getByLabel("Your name").fill("Ada Lovelace");
  await page.getByLabel("Email").fill("ada@example.com");
  await page.getByLabel("Password", { exact: true }).fill("correct horse battery staple");
  await page.getByRole("button", { name: "Continue" }).click();
  await expect(page.locator(".auth-step")).toHaveText("Step 2 of 3: two-step sign-in");
  await expect(page.getByRole("heading", { name: "Set up two-step sign-in" })).toBeVisible();
  await Promise.all([
    page.waitForRequest("**/api/v1/me/credentials/totp:begin"),
    page.getByRole("button", { name: "Continue" }).click(),
  ]);
  await expect(page.getByText("Add this key to your authenticator app, then type the code it shows.")).toBeVisible();
  await expect(page.getByText("JBSWY3DPEHPK3PXP")).toBeVisible();
});

test("an install that cannot seal an app secret offers the passkey only", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  await page.addInitScript(() => {
    // No WebAuthn in this browser.
    Object.defineProperty(window, "PublicKeyCredential", { value: undefined, configurable: true });
  });
  await stubApi(page, {
    "GET /api/v1/auth/setup/c0de": RECOVER,
    "GET /api/v1/auth/methods": { json: { ...AUTH_METHODS, authenticator_app: false } },
  });
  await open(page);
  await expect(page.getByRole("alert")).toBeVisible();
  await expect(page.getByRole("radio")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Continue" })).toBeDisabled();
});

test("a link that lost its code says what is missing and where the whole one comes from", async ({ page }) => {
  await stubApi(page);
  await page.goto("/setup");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("This setup link is not complete");
  await expect(page.locator("main")).toContainText("“krishiv admin init”");
  await expect(page.getByRole("link", { name: "Sign in" })).toHaveAttribute("href", "/login");
});

test("a refused link says a cut or mistyped one shows the same page", async ({ page }) => {
  await stubApi(page, { "GET /api/v1/auth/setup/c0de": { status: 404, json: ERROR("not_found") } });
  await open(page);
  await expect(page.locator("main")).toContainText(
    "A link that was cut short or mistyped shows this page too: check that you copied all of it.",
  );
});

test("a password of spaces only is caught before the call", async ({ page }) => {
  const stubs = await stubApi(page);
  await open(page);
  await fill(page, " ".repeat(12));
  await page.getByRole("button", { name: "Continue" }).click();
  await expect(page.getByLabel("Password", { exact: true })).toHaveAccessibleDescription(
    /Use a password that is not only spaces\.$/,
  );
  expect(stubs.sent.some((s) => s.path === "/api/v1/auth/setup")).toBe(false);
});
