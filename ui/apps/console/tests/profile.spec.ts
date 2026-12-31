// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// My profile: the person, their sign-in and passkeys, the theme and their sessions. Adding a passkey runs the
// ceremony and shows a first enrolment's recovery codes once; removing the last second step is the server's 409,
// said as such; sign out everywhere asks once, then lands on the sign-in page.
import { expect, test, type Page } from "@playwright/test";
import { AUTHENTICATOR_APP_SERVED, RECOVERY_CODES_SERVED } from "../src/lib/auth/served.ts";
import { answerWith, bodyOf, CHALLENGE, ENROLLED, ERROR, standInPasskey } from "./auth-helpers";
import { NOT_LOADED, refuseNewChunks } from "./chunks";
import { CREDENTIALS, NOW, stubApi, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

async function open(page: Page, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto("/me");
  await stubs.settled();
  return stubs;
}

const sent = (stubs: Awaited<ReturnType<typeof open>>, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);

/** Picks an action in a passkey's "…" menu. */
async function choose(page: Page, passkey: string, action: string) {
  await page.getByRole("button", { name: `More actions: ${passkey}` }).click();
  await page.getByRole("menuitem", { name: action, exact: true }).click();
}

test("the page shows the person, their sign-in, passkeys and sessions, this browser first", async ({ page }) => {
  await open(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("My profile");
  await expect(
    page.getByRole("navigation", { name: "Your account" }).getByRole("link", { name: "My profile" }),
  ).toHaveAttribute("aria-current", "page");
  const you = page.getByRole("region", { name: "You" });
  await expect(you.getByRole("definition")).toHaveText([/^Asha Rao\s*Change name$/, "asha@example.com"]);
  const signIn = page.getByRole("region", { name: "Sign-in" });
  await expect(signIn.getByRole("definition")).toHaveText([
    /^Set Sep 1, 2026\s*Change password$/,
    ...(AUTHENTICATOR_APP_SERVED ? [/^On, added Sep 1, 2026\s*Remove$/] : []),
    ...(RECOVERY_CODES_SERVED
      ? [/^8 codes left\s*Each code signs you in once if you lose your phone or passkey\.$/]
      : []),
  ]);
  const passkeys = page.getByRole("region", { name: "Your passkeys" }).getByRole("row");
  await expect(passkeys).toHaveCount(3);
  await expect(passkeys.nth(1).getByRole("cell")).toHaveText([
    "MacBook Touch ID",
    "Sep 1, 2026",
    /^Nov 28, 2026, /,
    "",
  ]);
  await expect(passkeys.nth(2).getByRole("cell").nth(2)).toHaveText("Never");
  const sessions = page.getByRole("region", { name: "Your sessions" }).getByRole("row");
  await expect(sessions).toHaveCount(4);
  await expect(sessions.nth(1).getByRole("cell").nth(0)).toHaveText("Chrome on macOS This browser");
  await expect(sessions.nth(1).getByRole("button")).toHaveCount(0);
  await expect(sessions.nth(2).getByRole("cell").nth(0)).toHaveText("krishiv CLI 0.3");
  await expect(sessions.nth(3).getByRole("cell").nth(0)).toHaveText("Safari on iPhone");
  await expect(page.getByRole("radio", { name: "System" })).toBeChecked();
});

test("Remove asks once, naming the passkey, then deletes it and reads the list again", async ({ page }) => {
  const stubs = await open(page);
  await choose(page, "YubiKey 5C", "Remove");
  const dialog = page.getByRole("dialog", { name: "Remove YubiKey 5C?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toBeVisible();
  const reads = sent(stubs, "GET", "/api/v1/me/credentials").length;
  await dialog.getByRole("button", { name: "Remove" }).click();
  await expect(page.getByRole("status")).toHaveText("YubiKey 5C removed.");
  expect(sent(stubs, "DELETE", "/api/v1/me/credentials/cred_01jde6x3rgf8xsrbaebxn7q34c")).toHaveLength(1);
  await expect.poll(() => sent(stubs, "GET", "/api/v1/me/credentials").length).toBeGreaterThan(reads);
});

test("Rename sends the passkey's new name, and the list shows it", async ({ page }) => {
  const stubs = await open(page);
  const path = "/api/v1/me/credentials/cred_01jde6x3rgf8xsrbaebxn7q34c:rename";
  await answerWith(
    page,
    "POST",
    path,
    { status: 503, json: ERROR("unavailable") },
    { json: { id: "cred_01jde6x3rgf8xsrbaebxn7q34c", kind: "passkey", name: "Desk key", created_at: NOW } },
  );
  const opener = page.getByRole("button", { name: "More actions: YubiKey 5C" });
  await choose(page, "YubiKey 5C", "Rename");
  const dialog = page.getByRole("dialog", { name: "Rename YubiKey 5C" });
  const name = dialog.getByRole("textbox");
  const save = dialog.getByRole("button", { name: "Save" });
  await expect(name).toHaveValue("YubiKey 5C");
  await fitsEverywhere(page, dialog, { modal: true });
  // An empty name is refused at its field, and saving the name it has closes the dialog without a call.
  await name.fill("  ");
  await save.click();
  await expect(name).toHaveAttribute("aria-invalid", "true");
  await expect(name).toBeFocused();
  await name.fill("YubiKey 5C");
  await save.click();
  await expect(dialog).toHaveCount(0);
  await expect(opener).toBeFocused();
  expect(sent(stubs, "POST", path)).toEqual([]);
  await choose(page, "YubiKey 5C", "Rename");
  await name.fill("  Desk key ");
  // A refusal keeps the dialog and what was typed.
  await save.click();
  await expect(name).toHaveAttribute("aria-invalid", "true");
  await expect(name).toBeFocused();
  await expect(name).toHaveValue("  Desk key ");
  const reads = sent(stubs, "GET", "/api/v1/me/credentials").length;
  expect(await bodyOf(page, path, () => save.click())).toEqual({ name: "Desk key" });
  await expect(dialog).toHaveCount(0);
  await expect.poll(() => sent(stubs, "GET", "/api/v1/me/credentials").length).toBeGreaterThan(reads);
});

test("removing the last second step says to add another first", async ({ page }) => {
  await open(page, {
    "DELETE /api/v1/me/credentials/cred_01jde6x3rgf8xsrbaebxn7q34c": {
      status: 409,
      json: ERROR("last_second_step"),
    },
  });
  await choose(page, "YubiKey 5C", "Remove");
  await page.getByRole("dialog", { name: "Remove YubiKey 5C?" }).getByRole("button", { name: "Remove" }).click();
  await expect(
    page.getByText(
      AUTHENTICATOR_APP_SERVED
        ? "This is your last second step. Add another passkey or an authenticator app first"
        : "This is your last passkey. Add another one first, then remove this one.",
    ),
  ).toBeVisible();
});

/** The server takes a new passkey, and answers with ten recovery codes. */
async function answerPasskey(page: Page) {
  await answerWith(page, "POST", "/api/v1/me/credentials/passkey:begin", {
    json: CHALLENGE({
      challenge: "Y2hhbGxlbmdl",
      rp: { name: "Krishiv" },
      user: { id: "dQ", name: "asha", displayName: "Asha Rao" },
      pubKeyCredParams: [],
    }),
  });
  await answerWith(page, "POST", "/api/v1/me/credentials/passkey:finish", { status: 201, json: ENROLLED("passkey") });
}

test("Add a passkey runs the ceremony, and shows recovery codes only where they are taken", async ({ page }) => {
  await standInPasskey(page);
  await open(page, { "GET /api/v1/me/credentials": { json: { items: [CREDENTIALS.items[0]] } } });
  await answerPasskey(page);
  await expect(page.getByText("No passkeys yet.")).toBeVisible();
  const finish = await bodyOf(page, "/api/v1/me/credentials/passkey:finish", () =>
    page.getByRole("button", { name: "Add a passkey" }).click(),
  );
  expect(finish).toEqual({ challenge_id: "ch-passkey", credential: { id: "new-passkey", type: "public-key" } });
  const codes = page.getByRole("dialog", { name: "Your recovery codes" });
  if (RECOVERY_CODES_SERVED) {
    await fitsEverywhere(page, codes, { modal: true });
    await expect(codes.getByRole("listitem")).toHaveCount(10);
    await codes.getByRole("button", { name: "I have saved them" }).click();
  }
  await expect(page.getByRole("status")).toHaveText("Passkey added.");
  await expect(codes).toBeHidden();
});

test("no second step is added until the dialog for its recovery codes has loaded", async ({ page }) => {
  test.skip(!RECOVERY_CODES_SERVED, "this release takes no one-time codes");
  await standInPasskey(page);
  const chunks = await refuseNewChunks(page);
  const stubs = await open(page, {
    "GET /api/v1/me/credentials": { json: { items: CREDENTIALS.items.filter((c) => c.kind !== "totp") } },
  });
  // The section with the area's pages is a part of its own: it has loaded before the next one fails.
  await expect(page.getByRole("navigation", { name: "Your account" }).getByRole("link").first()).toBeVisible();
  chunks.failing = true;
  await page.getByRole("button", { name: "Add a passkey" }).click();
  await expect(page.getByRole("heading", NOT_LOADED)).toBeVisible();
  await page.getByRole("button", { name: "Set up an authenticator app" }).click();
  await expect(page.getByText(/^The authenticator app could not be set up/)).toBeVisible();
  expect(chunks.refused).toBeGreaterThan(0);
  expect(sent(stubs, "POST", "/api/v1/me/credentials/passkey:begin")).toHaveLength(0);
  expect(sent(stubs, "POST", "/api/v1/me/credentials/totp:begin")).toHaveLength(0);
  // Once it loads, the next press adds the passkey and shows its codes.
  chunks.failing = false;
  await answerPasskey(page);
  await page.getByRole("button", { name: "Add a passkey" }).click();
  await expect(page.getByRole("dialog", { name: "Your recovery codes" })).toBeVisible();
  await expect(page.getByRole("heading", NOT_LOADED)).toHaveCount(0);
});

test("Set up an authenticator app shows the key and sends the code with its challenge", async ({ page }) => {
  test.skip(!AUTHENTICATOR_APP_SERVED, "this release takes no one-time codes");
  const stubs = await open(page, {
    "GET /api/v1/me/credentials": { json: { items: CREDENTIALS.items.filter((c) => c.kind !== "totp") } },
  });
  await page.getByRole("button", { name: "Set up an authenticator app" }).click();
  const dialog = page.getByRole("dialog", { name: "Set up an authenticator app" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog.getByText("JBSWY3DPEHPK3PXP")).toBeVisible();
  await expect(dialog.getByRole("link", { name: "Open in an authenticator app" })).toHaveAttribute(
    "href",
    /^otpauth:\/\/totp\//,
  );
  await expect(dialog.getByRole("button", { name: "Confirm" })).toBeDisabled();
  await dialog.getByLabel("Code from your authenticator app").fill(" 123456 ");
  await dialog.getByRole("button", { name: "Confirm" }).click();
  await expect(page.getByRole("status")).toHaveText("Authenticator app added.");
  const finish = sent(stubs, "POST", "/api/v1/me/credentials/totp:finish")[0];
  expect(finish?.request.postDataJSON()).toEqual({ challenge_id: "ch-totp", code: "123456" });
});

test("a theme is saved with the version it was read at, and applied", async ({ page }) => {
  const stubs = await open(page);
  await page.getByRole("radio", { name: "Dark" }).check();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await expect.poll(() => sent(stubs, "PATCH", "/api/v1/me").length).toBe(1);
  const patch = sent(stubs, "PATCH", "/api/v1/me")[0];
  expect(patch?.request.postDataJSON()).toEqual({ theme: "dark" });
  expect(await patch?.request.headerValue("If-Match")).toBe('"1"');
});

test("a new name is saved with the version read, and shown", async ({ page }) => {
  const stubs = await open(page);
  const you = page.getByRole("region", { name: "You" });
  await you.getByRole("button", { name: "Change name" }).click();
  const dialog = page.getByRole("dialog", { name: "Change your name" });
  await dialog.getByLabel("Name").fill("  Asha R. Rao ");
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(dialog).toBeHidden();
  const patch = sent(stubs, "PATCH", "/api/v1/me")[0];
  expect(patch?.request.postDataJSON()).toEqual({ name: "Asha R. Rao" });
  expect(await patch?.request.headerValue("If-Match")).toBe('"1"');
  await expect(page.getByText("Your name is now Asha R. Rao.")).toBeVisible();
  await expect(you.getByRole("definition").first()).toHaveText(/^Asha R\. Rao/);
});

test("a name changed elsewhere meanwhile is said, the profile read again and the typed name kept", async ({ page }) => {
  const stubs = await open(page, { "PATCH /api/v1/me": { status: 412, json: ERROR("precondition_failed") } });
  const reads = sent(stubs, "GET", "/api/v1/me").length;
  await page.getByRole("button", { name: "Change name" }).click();
  const dialog = page.getByRole("dialog", { name: "Change your name" });
  await dialog.getByLabel("Name").fill("Asha Two");
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(dialog.getByText(/was changed elsewhere and is shown as it is now/)).toBeVisible();
  await expect(dialog.getByLabel("Name")).toBeFocused();
  await expect(dialog.getByLabel("Name")).toHaveValue("Asha Two");
  await expect.poll(() => sent(stubs, "GET", "/api/v1/me").length).toBeGreaterThan(reads);
});

test("a time zone is saved, and this browser's is sent as a null", async ({ page }) => {
  const stubs = await open(page);
  const zone = page.getByLabel("Time zone");
  await zone.selectOption("Pacific/Kiritimati");
  await expect.poll(() => sent(stubs, "PATCH", "/api/v1/me").length).toBe(1);
  expect(sent(stubs, "PATCH", "/api/v1/me")[0]?.request.postDataJSON()).toEqual({ time_zone: "Pacific/Kiritimati" });
  await expect(page.getByText("Dates and times are now shown in Pacific/Kiritimati.")).toBeVisible();
  await zone.selectOption("");
  await expect.poll(() => sent(stubs, "PATCH", "/api/v1/me").length).toBe(2);
  expect(sent(stubs, "PATCH", "/api/v1/me")[1]?.request.postDataJSON()).toEqual({ time_zone: null });
  await expect(page.getByText("Dates and times now follow this browser's time zone.")).toBeVisible();
});

test("a password change checks the new one twice, says a wrong current one, then signs the others out", async ({
  page,
}) => {
  const stubs = await open(page);
  await page.getByRole("button", { name: "Change password" }).click();
  const dialog = page.getByRole("dialog", { name: "Change your password" });
  await dialog.getByRole("button", { name: "Change password" }).click();
  await expect(dialog.getByText("Type your current password.")).toBeVisible();
  await dialog.getByLabel("Current password").fill("wrong-password-1");
  await dialog.getByLabel("New password", { exact: true }).fill("short");
  await dialog.getByLabel("New password again").fill("short");
  await dialog.getByRole("button", { name: "Change password" }).click();
  await expect(dialog.locator(".k-field-msg").getByText("At least 8 characters.")).toBeVisible();
  await expect(dialog.getByLabel("New password", { exact: true })).toBeFocused();
  await dialog.getByLabel("New password", { exact: true }).fill(" ".repeat(12));
  await dialog.getByRole("button", { name: "Change password" }).click();
  await expect(dialog.getByText("Use a password that is not only spaces.")).toBeVisible();
  await dialog.getByLabel("New password", { exact: true }).fill("a long new password");
  await dialog.getByRole("button", { name: "Change password" }).click();
  await expect(dialog.getByText("The new passwords do not match.")).toBeVisible();
  await expect(dialog.getByLabel("New password again")).toBeFocused();
  await dialog.getByLabel("New password again").fill("a long new password");
  await dialog.getByRole("button", { name: "Change password" }).click();
  await expect(dialog.getByText("That is not your current password.")).toBeVisible();
  await expect(dialog.getByLabel("Current password")).toBeFocused();
  const sessionReads = sent(stubs, "GET", "/api/v1/me/sessions").length;
  await dialog.getByLabel("Current password").fill("the old password");
  await dialog.getByRole("button", { name: "Change password" }).click();
  await expect(dialog).toBeHidden();
  const posts = sent(stubs, "POST", "/api/v1/me/credentials/password:change");
  expect(posts.map((p) => p.request.postDataJSON())).toEqual([
    { current: "wrong-password-1", new: "a long new password" },
    { current: "the old password", new: "a long new password" },
  ]);
  // Never keyed: the server would keep a fast hash of a body that holds passwords.
  for (const p of posts) expect(p.request.headers()["idempotency-key"]).toBeUndefined();
  await expect(
    page.getByText("Your password is changed. Your other browsers and “krishiv login” are signed out."),
  ).toBeVisible();
  // Closing emptied the fields: opened again, the dialog asks afresh.
  await page.getByRole("button", { name: "Change password" }).click();
  await expect(dialog.getByLabel("Current password")).toHaveValue("");
  await expect(dialog.getByLabel("New password again")).toHaveValue("");
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect.poll(() => sent(stubs, "GET", "/api/v1/me/sessions").length).toBeGreaterThan(sessionReads);
});

test("a password change where the organization signs in without passwords says so, and keeps what was typed", async ({
  page,
}) => {
  await open(page);
  await answerWith(page, "POST", "/api/v1/me/credentials/password:change", {
    status: 403,
    json: ERROR("password_sign_in_off"),
  });
  await page.getByRole("button", { name: "Change password" }).click();
  const dialog = page.getByRole("dialog", { name: "Change your password" });
  const next = dialog.getByLabel("New password", { exact: true });
  await dialog.getByLabel("Current password").fill("the old password");
  await next.fill("a long new password");
  await dialog.getByLabel("New password again").fill("a long new password");
  await dialog.getByRole("button", { name: "Change password" }).click();
  await expect(dialog.getByText("Your organization signs in without passwords.")).toBeVisible();
  await expect(next).toHaveAttribute("aria-invalid", "true");
  await expect(next).toBeFocused();
  await expect(next).toHaveValue("a long new password");
});

test("a password refused after Cancel is not said when the dialog opens again", async ({ page }) => {
  await open(page);
  let answer = () => {};
  const held = new Promise<void>((resolve) => (answer = resolve));
  await page.route("**/api/v1/me/credentials/password:change", async (route) => {
    await held;
    await route.fallback();
  });
  await page.getByRole("button", { name: "Change password" }).click();
  const dialog = page.getByRole("dialog", { name: "Change your password" });
  await dialog.getByLabel("Current password").fill("wrong-password-1");
  await dialog.getByLabel("New password", { exact: true }).fill("a long new password");
  await dialog.getByLabel("New password again").fill("a long new password");
  await dialog.getByRole("button", { name: "Change password" }).click();
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(dialog).toBeHidden();
  const refused = page.waitForResponse("**/api/v1/me/credentials/password:change");
  answer();
  await (await refused).finished();
  // The refusal is on the closed dialog before it is opened again.
  const said = page.getByText("That is not your current password.");
  await expect(said).toHaveCount(1);
  await page.getByRole("button", { name: "Change password" }).click();
  await expect(dialog).toBeVisible();
  await expect(said).toHaveCount(0);
});

test("the headings and fields explain themselves in their help", async ({ page }) => {
  await open(page);
  await page.getByRole("button", { name: "Help: Passkeys" }).click();
  await expect(page.getByRole("dialog", { name: "Help: Passkeys" })).toBeVisible();
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: "Help: Time zone" }).click();
  await expect(page.getByRole("dialog", { name: "Help: Time zone" })).toBeVisible();
});

test("the name and password dialogs fit every width", async ({ page }) => {
  await open(page);
  await page.getByRole("button", { name: "Change name" }).click();
  const name = page.getByRole("dialog", { name: "Change your name" });
  await fitsEverywhere(page, name, { modal: true });
  await name.getByRole("button", { name: "Cancel" }).click();
  await page.getByRole("button", { name: "Change password" }).click();
  await fitsEverywhere(page, page.getByRole("dialog", { name: "Change your password" }), { modal: true });
});

test("a theme the server refuses goes back, and says why", async ({ page }) => {
  const stubs = await open(page, { "PATCH /api/v1/me": { status: 412, json: ERROR("precondition_failed") } });
  // A click, not check(): check() asserts the radio stays checked, and the page rightly unchecks it again as soon as
  // the refusal comes back, which can be before Playwright looks.
  await page.getByRole("radio", { name: "Light" }).click();
  await expect.poll(() => sent(stubs, "PATCH", "/api/v1/me").length).toBe(1);
  expect(sent(stubs, "PATCH", "/api/v1/me")[0]?.request.postDataJSON()).toEqual({ theme: "light" });
  await expect(page.getByText("Your theme was not saved. refused")).toBeVisible();
  await expect(page.getByRole("radio", { name: "System" })).toBeChecked();
  await expect(page.locator("html")).not.toHaveAttribute("data-theme", "light");
});

test("Sign out ends one other session", async ({ page }) => {
  const stubs = await open(page);
  await page.getByRole("button", { name: "More actions: Safari on iPhone at 192.0.2.44" }).click();
  await page.getByRole("menuitem", { name: "Sign out", exact: true }).click();
  await expect(page.getByRole("status")).toHaveText("Safari on iPhone at 192.0.2.44 signed out.");
  expect(sent(stubs, "DELETE", "/api/v1/me/sessions/ses_01jde6x3rgf8xsrbaebxn7q34c")).toHaveLength(1);
});

test("Sign out everywhere asks once, then lands on the sign-in page", async ({ page }) => {
  const stubs = await open(page);
  await page
    .getByRole("region", { name: "Where you are signed in" })
    .getByRole("button", { name: "Sign out everywhere" })
    .click();
  const dialog = page.getByRole("dialog", { name: "Sign out everywhere?" });
  await expect(dialog).toContainText("The tokens under My tokens keep working.");
  expect(sent(stubs, "POST", "/api/v1/me/sessions:revoke-all")).toHaveLength(0);
  await dialog.getByRole("button", { name: "Sign out everywhere" }).click();
  await page.waitForURL("**/login");
  expect(sent(stubs, "POST", "/api/v1/me/sessions:revoke-all")).toHaveLength(1);
});

test("a failed read of the sessions says so and offers a retry", async ({ page }) => {
  await open(page, { "GET /api/v1/me/sessions": { status: 500, json: ERROR("internal") } });
  const section = page.getByRole("region", { name: "Where you are signed in" });
  // A 5xx is tried twice more, 1 s and then 2 s apart (#lib/query.ts, TanStack's backoff), so the error shows after
  // at least 3 s: the default 5 s wait left under 2 s for three answers and a render on a loaded machine.
  await expect(section.getByRole("button", { name: /Try again|Retry/ })).toBeVisible({ timeout: 15_000 });
  await expect(page.getByRole("region", { name: "Your passkeys" })).toBeVisible();
});
