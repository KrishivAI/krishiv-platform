// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The mail server's page: connecting one, keeping or typing the password again, the refusals, a change made elsewhere,
// the test and its answers, removing it; and what a set server changes where a sign-in is reset or a person invited.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { MAIL, MAIL_SERVER, mailSet } from "./mail-stubs";
import { addedPerson, ME, NOW, PEOPLE, RESET_CODE, stubApi, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

const PASSWORD = "not-a-real-password";
const PRIYA = PEOPLE.items[3];
const RESET = `/api/v1/org/people/${PRIYA?.id}:reset-credentials`;

async function open(page: Page, overrides: Overrides = {}, path = "/org/mail") {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}
type Stubs = Awaited<ReturnType<typeof open>>;
const sentTo = (stubs: Stubs, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);
const field = (page: Page, name: string) => page.getByRole("main").getByLabel(name, { exact: true });
const save = (page: Page) => page.getByRole("button", { name: "Save", exact: true }).click();
let later = 0;
/** The page comes back to the front, later than what it read is good for. */
async function refresh(page: Page) {
  later += 60_000;
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + later));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
}
const sendTest = (page: Page) => page.getByRole("button", { name: "Send a test" });
const refused = (...details: { field: string; problem: string }[]) => ({
  error: { code: "invalid_request", message: "The mail server is not accepted.", support_id: "s-1", details },
});

test("a mail server is connected: everything typed is sent, on version 0, and the password leaves the page", async ({
  page,
}) => {
  const stubs = await open(page, { [`PUT ${MAIL}`]: { json: { ...MAIL_SERVER, version: 1 } } });
  await expect(page.getByRole("main")).toContainText("Until then you copy each link yourself.");
  await expect(sendTest(page)).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Remove" })).toHaveCount(0);
  await expect(field(page, "Port")).toHaveValue("587");
  await expect(field(page, "Encryption")).toHaveValue("starttls");
  await field(page, "Host").fill(" smtp.example.com ");
  await field(page, "User name").fill("krishiv");
  await field(page, "Password").fill(PASSWORD);
  await field(page, "Sender address").fill("krishiv@example.com");
  await field(page, "Sender name").fill("Acme data");
  await save(page);
  await expect(page.getByRole("status").filter({ hasText: "Saved." })).toBeFocused();
  const puts = sentTo(stubs, "PUT", MAIL);
  expect(puts.map((s) => s.request.postDataJSON())).toEqual([
    {
      host: "smtp.example.com",
      port: 587,
      encryption: "starttls",
      from_address: "krishiv@example.com",
      from_name: "Acme data",
      username: "krishiv",
      password: PASSWORD,
    },
  ]);
  expect(await puts[0]?.request.headerValue("If-Match")).toBe('"0"');
  await expect(field(page, "Password")).toHaveValue("");
  await expect(sendTest(page)).toBeEnabled();
});

test("an empty form names what is missing and sends nothing", async ({ page }) => {
  const stubs = await open(page);
  await save(page);
  await expect(page.getByText("Enter the host name of the mail server.")).toBeVisible();
  await expect(page.getByText("Enter an email address, such as krishiv@example.com.")).toBeVisible();
  await expect(field(page, "Host")).toBeFocused();
  await fitsEverywhere(page, page.getByRole("main"));
  expect(sentTo(stubs, "PUT", MAIL)).toHaveLength(0);
});

test("the saved password is kept while host, port and user name stay, and is not sent", async ({ page }) => {
  const stubs = await open(page, {
    ...mailSet(),
    [`PUT ${MAIL}`]: { json: { ...MAIL_SERVER, from_name: "Acme", version: 4 } },
  });
  await expect(field(page, "Password")).toHaveValue("");
  await expect(field(page, "Password")).toHaveAttribute("placeholder", "A password is set");
  await save(page);
  await expect(page.getByRole("status").getByText("Saved.")).toBeVisible();
  expect(sentTo(stubs, "PUT", MAIL)).toHaveLength(0);
  await field(page, "Sender name").fill("Acme");
  await save(page);
  await expect(page.getByRole("status").getByText("Saved.")).toBeVisible();
  const puts = sentTo(stubs, "PUT", MAIL);
  expect(puts).toHaveLength(1);
  expect(puts[0]?.request.postDataJSON()).not.toHaveProperty("password");
  expect(await puts[0]?.request.headerValue("If-Match")).toBe('"3"');
});

for (const [name, change] of [
  ["Host", (page: Page) => field(page, "Host").fill("smtp.example.org")],
  ["Port", (page: Page) => field(page, "Port").selectOption("2525")],
  ["User name", (page: Page) => field(page, "User name").fill("other")],
] as const) {
  test(`another value of ${name} asks for the password again before anything is sent`, async ({ page }) => {
    const stubs = await open(page, mailSet());
    await expect(page.getByText("Leave it empty to keep it")).toBeVisible();
    await change(page);
    await expect(page.getByText(/^Type the password again\. The saved one belongs to /)).toBeVisible();
    await expect(page.getByText("Leave it empty to keep it")).toHaveCount(0);
    await expect(field(page, "Password")).not.toHaveAttribute("placeholder");
    await save(page);
    await expect(field(page, "Password")).toBeFocused();
    expect(sentTo(stubs, "PUT", MAIL)).toHaveLength(0);
  });
}

test("no encryption is refused at the field while there is a user name", async ({ page }) => {
  const stubs = await open(page, mailSet());
  await field(page, "Encryption").selectOption({ label: "None" });
  await expect(page.getByText("Without encryption the password could be read on its way.")).toBeVisible();
  await save(page);
  await expect(field(page, "Encryption")).toBeFocused();
  expect(sentTo(stubs, "PUT", MAIL)).toHaveLength(0);
});

test("what the server refuses is said at its fields, and what was typed stays", async ({ page }) => {
  await open(page, {
    ...mailSet(),
    [`PUT ${MAIL}`]: { status: 400, json: refused({ field: "host", problem: "must be a host name" }) },
  });
  await field(page, "Host").fill("smtp example");
  await field(page, "Password").fill(PASSWORD);
  await save(page);
  await expect(page.getByText("Enter a host name or an IP address.")).toBeVisible();
  await expect(field(page, "Host")).toBeFocused();
  await expect(field(page, "Host")).toHaveValue("smtp example");
  await expect(field(page, "Password")).toHaveValue(PASSWORD);
});

test("a change made elsewhere is said, keeps what is typed, and the next Save is on the new version", async ({
  page,
}) => {
  const overrides: Overrides = { ...mailSet() };
  const stubs = await open(page, overrides);
  await field(page, "Sender name").fill("Acme");
  overrides[`PUT ${MAIL}`] = { status: 412, json: ERROR("conflict") };
  overrides[`GET ${MAIL}`] = { json: { ...MAIL_SERVER, from_address: "data@example.com", version: 5 } };
  await save(page);
  await expect(page.getByRole("alert")).toContainText("Someone else changed the mail server");
  await expect(field(page, "Sender name")).toHaveValue("Acme");
  await expect(field(page, "Sender address")).toHaveValue("data@example.com");
  overrides[`PUT ${MAIL}`] = { json: { ...MAIL_SERVER, version: 6 } };
  await save(page);
  await expect(page.getByRole("status").getByText("Saved.")).toBeVisible();
  const puts = sentTo(stubs, "PUT", MAIL);
  expect(await Promise.all(puts.map((s) => s.request.headerValue("If-Match")))).toEqual(['"3"', '"5"']);
});

for (const [name, now] of [
  ["host", { host: "smtp.example.net" }],
  ["port", { port: 465 }],
  ["user name", { username: "other" }],
] as const)
  test(`a password typed for one ${name} is not sent to another that was set elsewhere`, async ({ page }) => {
    const overrides: Overrides = { ...mailSet() };
    const stubs = await open(page, overrides);
    await field(page, "Password").fill(PASSWORD);
    overrides[`PUT ${MAIL}`] = { status: 412, json: ERROR("conflict") };
    overrides[`GET ${MAIL}`] = { json: { ...MAIL_SERVER, ...now, version: 5 } };
    await save(page);
    await expect(page.getByRole("alert")).toContainText("so it is cleared");
    await expect(field(page, "Password")).toHaveValue("");
    await expect(field(page, "Password")).toBeFocused();
    await expect(page.getByText("The mail server has changed since you typed it.")).toBeVisible();
    await expect(page.getByText("Leave it empty to keep it")).toHaveCount(0);
    await fitsEverywhere(page, page.getByRole("main"));
    await save(page);
    await expect(field(page, "Password")).toBeFocused();
    expect(sentTo(stubs, "PUT", MAIL)).toHaveLength(1);
    overrides[`PUT ${MAIL}`] = { json: { ...MAIL_SERVER, ...now, version: 6 } };
    await field(page, "Password").fill(`${PASSWORD}-2`);
    await save(page);
    await expect(page.getByRole("status").getByText("Saved.")).toBeVisible();
    const last = sentTo(stubs, "PUT", MAIL)[1];
    expect(last?.request.postDataJSON()).toMatchObject({ ...now, password: `${PASSWORD}-2` });
    expect(await last?.request.headerValue("If-Match")).toBe('"5"');
  });

const ELSEWHERE = { json: { ...MAIL_SERVER, host: "smtp.example.net", version: 5 } };
const changedAlert = (page: Page) => page.getByRole("alert").filter({ hasText: "The form still shows it as it was." });

for (const when of ["before", "while", "after"] as const)
  test(`a refresh ${when} the password is typed does not change the host, and is said`, async ({ page }) => {
    const overrides: Overrides = { ...mailSet() };
    const stubs = await open(page, overrides);
    const password = field(page, "Password");
    const first = { before: 0, while: 4, after: PASSWORD.length }[when];
    await password.focus();
    await password.pressSequentially(PASSWORD.slice(0, first));
    overrides[`GET ${MAIL}`] = ELSEWHERE;
    await refresh(page);
    await expect(changedAlert(page)).toBeVisible();
    await expect(field(page, "Host")).toHaveValue(MAIL_SERVER.host);
    await expect(sendTest(page)).toHaveCount(0);
    await expect(password).toBeFocused();
    await password.pressSequentially(PASSWORD.slice(first));
    await expect(password).toHaveValue(PASSWORD);
    await fitsEverywhere(page, page.getByRole("main"));
    overrides[`PUT ${MAIL}`] = { status: 412, json: ERROR("conflict") };
    await save(page);
    await expect(page.getByRole("alert")).toContainText("so it is cleared");
    await expect(changedAlert(page)).toHaveCount(0);
    await expect(field(page, "Host")).toHaveValue("smtp.example.net");
    await expect(password).toHaveValue("");
    await save(page);
    await expect(password).toBeFocused();
    const puts = sentTo(stubs, "PUT", MAIL);
    expect(await Promise.all(puts.map((s) => s.request.headerValue("If-Match")))).toEqual(['"3"']);
  });

test("a refresh after another field was typed does not change the host the password is for", async ({ page }) => {
  const overrides: Overrides = { ...mailSet() };
  const stubs = await open(page, overrides);
  await field(page, "Sender name").fill("Acme");
  overrides[`GET ${MAIL}`] = ELSEWHERE;
  await refresh(page);
  await expect(changedAlert(page)).toBeVisible();
  await field(page, "Password").fill(PASSWORD);
  overrides[`PUT ${MAIL}`] = { status: 412, json: ERROR("conflict") };
  await save(page);
  await expect(field(page, "Password")).toHaveValue("");
  await expect(field(page, "Sender name")).toHaveValue("Acme");
  await save(page);
  await expect(field(page, "Password")).toBeFocused();
  expect(sentTo(stubs, "PUT", MAIL)).toHaveLength(1);
});

test("what was changed elsewhere is shown when the person asks for it", async ({ page }) => {
  const overrides: Overrides = { ...mailSet() };
  const stubs = await open(page, overrides);
  overrides[`GET ${MAIL}`] = ELSEWHERE;
  await refresh(page);
  const show = page.getByRole("button", { name: "Show it as it is now" });
  await show.click();
  await expect(page.getByRole("alert")).toBeFocused();
  await expect(page.getByRole("alert")).toContainText("The form shows it as it is now.");
  await expect(field(page, "Host")).toHaveValue("smtp.example.net");
  await expect(sendTest(page)).toBeEnabled();
  await field(page, "Password").fill(PASSWORD);
  overrides[`GET ${MAIL}`] = { status: 404, json: ERROR("not_found") };
  await refresh(page);
  await expect(page.getByRole("alert").filter({ hasText: "was removed while you were here" })).toBeVisible();
  await show.click();
  await expect(page.getByRole("alert")).toContainText("Someone else removed the mail server");
  await expect(field(page, "Password")).toHaveValue("");
  await expect(field(page, "Host")).toHaveValue("");
  expect(sentTo(stubs, "PUT", MAIL)).toHaveLength(0);
});

test("a typed password stays when its host, port and user name do", async ({ page }) => {
  const overrides: Overrides = { ...mailSet() };
  await open(page, overrides);
  await field(page, "Host").fill("smtp.example.org");
  await field(page, "Password").fill(PASSWORD);
  overrides[`PUT ${MAIL}`] = { status: 412, json: ERROR("conflict") };
  overrides[`GET ${MAIL}`] = { json: { ...MAIL_SERVER, from_address: "data@example.com", version: 5 } };
  await save(page);
  await expect(page.getByRole("alert")).toContainText("What you typed is kept");
  await expect(field(page, "Password")).toHaveValue(PASSWORD);
  await expect(field(page, "Host")).toHaveValue("smtp.example.org");
});

test("a test goes out with the saved settings only, and the answer says to look in the inbox", async ({ page }) => {
  const stubs = await open(page, { ...mailSet(), [`POST ${MAIL}:test`]: { json: { outcome: "sent" } } });
  const main = page.getByRole("main");
  await expect(main).toContainText(`It goes to ${ME.email}, with the saved settings`);
  await field(page, "Sender name").fill("Acme");
  await expect(sendTest(page)).toBeDisabled();
  await expect(main).toContainText("Save first: a test uses the saved settings");
  await field(page, "Sender name").fill(MAIL_SERVER.from_name);
  await sendTest(page).click();
  await expect(main).toContainText("The mail server took the test");
  await expect(main).toContainText("Now look in your inbox");
  await expect(page.getByRole("button", { name: "Send again" })).toBeVisible();
  const posts = sentTo(stubs, "POST", `${MAIL}:test`);
  expect(posts).toHaveLength(1);
  expect(posts[0]?.request.postData()).toBeNull();
  expect(await posts[0]?.request.headerValue("Idempotency-Key")).toBeTruthy();
});

test("a test that finds no server says what is there by now, and the form changes only when asked", async ({
  page,
}) => {
  const overrides: Overrides = { ...mailSet(), [`POST ${MAIL}:test`]: { status: 404, json: ERROR("not_found") } };
  await open(page, overrides);
  const host = field(page, "Host");
  const before = await host.inputValue();
  const show = page.getByRole("button", { name: "Show it as it is now" });
  overrides[`GET ${MAIL}`] = ELSEWHERE;
  await sendTest(page).click();
  await expect(page.getByRole("alert")).toContainText("The form still shows it as it was.");
  await expect(host).toHaveValue(before);
  await show.click();
  await expect(host).toHaveValue("smtp.example.net");
  overrides[`GET ${MAIL}`] = { status: 404, json: ERROR("not_found") };
  await sendTest(page).click();
  await expect(page.getByRole("alert").filter({ hasText: "was removed while you were here" })).toBeVisible();
  await expect(host).toHaveValue("smtp.example.net");
  await show.click();
  await expect(host).toHaveValue("");
});

test("a late answer that there was no server does not change the form under a password about to be typed", async ({
  page,
}) => {
  const overrides: Overrides = { ...mailSet(), [`POST ${MAIL}:test`]: { status: 404, json: ERROR("not_found") } };
  await open(page, overrides);
  const host = field(page, "Host");
  const before = await host.inputValue();
  let answer = () => {};
  const held = new Promise<void>((done) => (answer = done));
  await page.route(`**${MAIL}:test`, async (route) => {
    await held;
    await route.fallback();
  });
  await sendTest(page).click();
  overrides[`GET ${MAIL}`] = ELSEWHERE;
  await field(page, "Password").focus();
  answer();
  await expect(page.getByRole("alert")).toContainText("The form still shows it as it was.");
  await expect(host).toHaveValue(before);
  await expect(field(page, "Password")).toBeFocused();
});

test("a test that failed says why and what to do; one without an answer in time is not called unsent", async ({
  page,
}) => {
  const overrides: Overrides = {
    ...mailSet(),
    [`POST ${MAIL}:test`]: {
      headers: { "X-Request-Id": "req_sample_535" },
      json: { outcome: "failed", reason: "sign_in", smtp_code: 535 },
    },
  };
  const stubs = await open(page, overrides);
  await sendTest(page).click();
  const main = page.getByRole("main");
  await expect(
    main.getByRole("heading", { name: "The mail server refused the user name or the password" }),
  ).toBeVisible();
  await expect(main).toContainText("No email was sent. Type the password again");
  await page.getByText("Details for support").click();
  await expect(main).toContainText("535");
  await expect(main).toContainText("req_sample_535");
  await fitsEverywhere(page, main);
  overrides[`POST ${MAIL}:test`] = { json: { outcome: "failed", reason: "timeout" } };
  await sendTest(page).click();
  await expect(main).toContainText("The email may still arrive.");
  await expect(main).not.toContainText("No email was sent");
  // Each is a new test, not a repeat of the one before.
  const keys = sentTo(stubs, "POST", `${MAIL}:test`).map((s) => s.request.headers()["idempotency-key"]);
  expect(keys).toEqual([expect.stringMatching(/./), expect.stringMatching(/./)]);
  expect(new Set(keys).size).toBe(2);
});

test("removing asks first, on the version shown, and the page starts anew", async ({ page }) => {
  const stubs = await open(page, { ...mailSet(), [`DELETE ${MAIL}`]: { status: 204 } });
  await page.getByRole("button", { name: "Remove" }).click();
  const dialog = page.getByRole("dialog", { name: "Remove the mail server?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await dialog.getByRole("button", { name: "Remove" }).click();
  await expect(page.getByRole("status").filter({ hasText: "The mail server is removed." })).toBeFocused();
  await expect(field(page, "Host")).toHaveValue("");
  await expect(sendTest(page)).toHaveCount(0);
  const sent = sentTo(stubs, "DELETE", MAIL);
  expect(await Promise.all(sent.map((s) => s.request.headerValue("If-Match")))).toEqual(['"3"']);
});

test("a server changed elsewhere is not removed without a second look", async ({ page }) => {
  const overrides: Overrides = { ...mailSet(), [`DELETE ${MAIL}`]: { status: 412, json: ERROR("conflict") } };
  const stubs = await open(page, overrides);
  await page.getByRole("button", { name: "Remove" }).click();
  overrides[`GET ${MAIL}`] = { json: { ...MAIL_SERVER, version: 4 } };
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Remove" }).click();
  await expect(dialog.getByRole("alert")).toContainText("Remove it all the same?");
  overrides[`DELETE ${MAIL}`] = { status: 204 };
  await dialog.getByRole("button", { name: "Remove" }).click();
  await expect(dialog).toHaveCount(0);
  const sent = sentTo(stubs, "DELETE", MAIL);
  expect(await Promise.all(sent.map((s) => s.request.headerValue("If-Match")))).toEqual(['"3"', '"4"']);
});

test("a refresh while the question is open does not change what is removed", async ({ page }) => {
  const overrides: Overrides = { ...mailSet(), [`DELETE ${MAIL}`]: { status: 412, json: ERROR("conflict") } };
  const stubs = await open(page, overrides);
  await page.getByRole("button", { name: "Remove" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toBeVisible();
  overrides[`GET ${MAIL}`] = { json: { ...MAIL_SERVER, host: "smtp.example.net", version: 4 } };
  await refresh(page);
  await expect(page.getByText("The form still shows it as it was.")).toBeAttached();
  await dialog.getByRole("button", { name: "Remove" }).click();
  await expect(dialog.getByRole("alert")).toContainText("Remove it all the same?");
  overrides[`GET ${MAIL}`] = { json: { ...MAIL_SERVER, version: 5 } };
  const reads = sentTo(stubs, "GET", MAIL).length;
  await refresh(page);
  await expect.poll(() => sentTo(stubs, "GET", MAIL).length).toBeGreaterThan(reads);
  await stubs.settled();
  await dialog.getByRole("button", { name: "Remove" }).click();
  await expect.poll(() => sentTo(stubs, "DELETE", MAIL).length).toBe(2);
  const sent = sentTo(stubs, "DELETE", MAIL);
  expect(await Promise.all(sent.map((s) => s.request.headerValue("If-Match")))).toEqual(['"3"', '"4"']);
});

test("who may not read it is told whom to ask", async ({ page }) => {
  await open(page, { [`GET ${MAIL}`]: { status: 403, json: ERROR("permission_denied") } });
  await expect(page.getByRole("heading", { name: "Only for organization admins" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Save" })).toHaveCount(0);
});

const PERSON = `/org/people/${PRIYA?.id}`;
const PENDING = PEOPLE.items.find((p) => p.state === "pending");

for (const [outcome, says] of [
  ["not_requested", "in a way you know is theirs"],
  ["not_configured", `Send this link to ${PENDING?.email}.`],
] as const)
  test(`a new link whose email is ${outcome} says whom to give it to`, async ({ page }) => {
    await open(
      page,
      { [`POST /api/v1/org/people/${PENDING?.id}:reinvite`]: { json: { ...RESET_CODE, email: { outcome } } } },
      `/org/people/${PENDING?.id}`,
    );
    await page.getByRole("main").getByRole("button", { name: "New link" }).click();
    const ready = page.getByRole("dialog", { name: "Invitation ready" });
    await expect(ready).toContainText(says);
    if (outcome === "not_requested") await expect(ready).not.toContainText(PENDING?.email ?? "");
  });
async function reset(page: Page) {
  await page.getByRole("main").getByRole("button", { name: "Reset sign-in", exact: true }).click();
  return page.getByRole("dialog", { name: "Reset sign-in for Priya Shah?" });
}

test("a reset link is emailed only to an address the admin types", async ({ page }) => {
  const stubs = await open(
    page,
    { ...mailSet(), [`POST ${RESET}`]: { json: { ...RESET_CODE, email: { outcome: "sent" } } } },
    PERSON,
  );
  const dialog = await reset(page);
  await expect(dialog.getByRole("radio", { name: /^Show me the link/ })).toBeChecked();
  await dialog.getByRole("radio", { name: /^Email the link/ }).check();
  const address = dialog.getByLabel("Email address of Priya Shah");
  await expect(address).toHaveValue("");
  await expect(dialog).not.toContainText("priya.shah@example.com");
  await fitsEverywhere(page, dialog, { modal: true });
  await dialog.getByRole("button", { name: "Reset" }).click();
  await expect(dialog).toContainText("Enter their email address.");
  expect(sentTo(stubs, "POST", RESET)).toHaveLength(0);
  await address.fill("priya.shah@example.com");
  await dialog.getByRole("button", { name: "Reset" }).click();
  const done = page.getByRole("dialog", { name: "Sign-in reset" });
  await expect(done).toContainText("The link was emailed to priya.shah@example.com.");
  await expect(done.getByRole("textbox", { name: "Reset link for Priya Shah" })).toHaveValue(RESET_CODE.url);
  expect(sentTo(stubs, "POST", RESET).map((s) => s.request.postDataJSON())).toEqual([
    { email_to: "priya.shah@example.com" },
  ]);
});

test("an address that is not theirs resets nothing and stays to be changed", async ({ page }) => {
  await open(
    page,
    {
      ...mailSet(),
      [`POST ${RESET}`]: {
        status: 400,
        json: refused({ field: "email_to", problem: "is not the address of this person" }),
      },
    },
    PERSON,
  );
  const dialog = await reset(page);
  await dialog.getByRole("radio", { name: /^Email the link/ }).check();
  const address = dialog.getByLabel("Email address of Priya Shah");
  const addressHelp = "Be sure it is theirs";
  await expect(dialog).toContainText(addressHelp);
  await address.fill("someone@example.net");
  await dialog.getByRole("button", { name: "Reset" }).click();
  await expect(dialog).toContainText("This is not the address saved for Priya Shah. Nothing was reset");
  await expect(dialog).not.toContainText(addressHelp);
  await expect(address).toHaveValue("someone@example.net");
  await expect(address).toHaveAttribute("aria-invalid", "true");
});

test("without a mail server, or with the link asked for, a reset names no address", async ({ page }) => {
  const stubs = await open(page, {}, PERSON);
  const dialog = await reset(page);
  await expect(dialog.getByRole("button", { name: "Reset" })).toBeEnabled();
  await expect(dialog.getByRole("radio")).toHaveCount(0);
  await dialog.getByRole("button", { name: "Reset" }).click();
  await expect(page.getByRole("dialog", { name: "Sign-in reset" })).toContainText("Send this link to Priya Shah.");
  expect(sentTo(stubs, "POST", RESET).map((s) => s.request.postData())).toEqual([null]);
});

test("a reset whose email failed says so, and the link is the way", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await open(
    page,
    {
      ...mailSet(),
      [`POST ${RESET}`]: { json: { ...RESET_CODE, email: { outcome: "failed", reason: "connect" } } },
    },
    PERSON,
  );
  const dialog = await reset(page);
  await dialog.getByRole("radio", { name: /^Email the link/ }).check();
  await dialog.getByLabel("Email address of Priya Shah").fill("priya.shah@example.com");
  await dialog.getByRole("button", { name: "Reset" }).click();
  const done = page.getByRole("dialog", { name: "Sign-in reset" });
  await expect(done.getByRole("alert")).toContainText("The email was not sent");
  await expect(done.getByRole("alert")).toContainText(
    "The sign-in is reset, so send this link to Priya Shah yourself.",
  );
  // Selected, and too long for a phone: its start shows.
  const link = done.getByRole("textbox", { name: "Reset link for Priya Shah" });
  await expect(link).toBeFocused();
  expect(await link.evaluate((at: HTMLInputElement) => at.scrollWidth > at.clientWidth)).toBe(true);
  await expect.poll(() => link.evaluate((at: HTMLInputElement) => at.scrollLeft)).toBe(0);
  expect(await link.evaluate((at: HTMLInputElement) => (at.selectionEnd ?? 0) - (at.selectionStart ?? 0))).toBe(
    RESET_CODE.url.length,
  );
});

test("invitations say who was emailed and who was not", async ({ page }) => {
  const answer = (name: string, email: object) => {
    const a = addedPerson({ name, email: `${name.toLowerCase()}@example.com` });
    return { status: 201, json: { ...a, invitation: { ...a.invitation, email } } };
  };
  await open(
    page,
    {
      ...mailSet(),
      "POST /api/v1/org/people": [
        answer("Ana", { outcome: "sent" }),
        answer("Ben", { outcome: "failed", reason: "recipient_refused" }),
      ],
    },
    "/org/people",
  );
  await page.getByRole("button", { name: "Invite" }).click();
  const form = page.getByRole("dialog", { name: "Invite people" });
  await form.getByLabel("Email").fill("Ana <ana@example.com>, Ben <ben@example.com>");
  await form.getByRole("button", { name: "Make 2 invitations" }).click();
  const ready = page.getByRole("dialog", { name: "2 invitations ready" });
  await expect(ready).toContainText("Send each person who got no email their own link.");
  await expect(ready.getByRole("listitem").filter({ hasText: "Ana" })).toContainText("Emailed");
  await expect(ready.getByRole("listitem").filter({ hasText: "Ben" })).toContainText(
    "Not emailed: The mail server does not take mail for this address",
  );
});
