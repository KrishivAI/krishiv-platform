// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Who is signed in, over the tabs of one browser: every signed-in area is covered until the server names the same
// person, for another one the page is loaded anew without a question, and each way a session begins or ends is told to
// the other tabs.
import { expect, test, type BrowserContext, type Locator, type Page } from "@playwright/test";
import { answerWith, ERROR } from "./auth-helpers";
import { editPage, SALES_PAGE } from "./dashboards-stubs";
import { ME, NOW, setupLink, stubApi, type Overrides } from "./stubs";

const OTHER = { json: { ...ME, id: "usr_01jde6x3rgf8xsrbaebxn7q35b", name: "Omar Haddad" } };
const ENDED = { status: 401, json: ERROR("KRISHIV_UNAUTHENTICATED") };

const cover = (page: Page) => page.getByRole("dialog", { name: "Loading" });
const comeBack = (page: Page) => page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
const asOmar = (page: Page) => page.getByRole("button", { name: /^Signed in as Omar Haddad/ });
/** The window that a click on the middle of `what` meets. */
const metAt = (what: Locator) =>
  what.evaluate((el) => {
    const { x, y, width, height } = el.getBoundingClientRect();
    return document
      .elementFromPoint(x + width / 2, y + height / 2)
      ?.closest("dialog")
      ?.getAttribute("aria-label");
  });

/** A page that shows a new token's secret. */
async function withSecret(page: Page, overrides: Overrides = {}): Promise<Locator> {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto("/me/tokens");
  await stubs.settled();
  await page.getByRole("button", { name: "New token" }).click();
  await page.getByLabel("Name").fill("ci");
  await page.getByRole("button", { name: "Create token" }).click();
  const secret = page.getByLabel("The token's secret");
  await expect(secret).toBeVisible();
  return secret;
}

/** A dashboard with a change that is not saved. Returns what the browser asked. */
async function withChange(page: Page, overrides: Overrides): Promise<string[]> {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, Object.assign(overrides, editPage()));
  await page.goto(`${SALES_PAGE}/edit`);
  await stubs.settled();
  const asked: string[] = [];
  page.on("dialog", (d) => {
    asked.push(d.type());
    void d.dismiss();
  });
  await title(page).fill("Half done");
  return asked;
}
const title = (page: Page) =>
  page.getByRole("complementary", { name: "Dashboard settings" }).getByLabel("Title", { exact: true });

test("a new token's secret is covered until the server names the same person, and gone for another one", async ({
  page,
}) => {
  const overrides: Overrides = {};
  const secret = await withSecret(page, overrides);
  overrides["GET /api/v1/me"] = { status: 503, json: ERROR("unavailable") };
  await comeBack(page);
  const again = cover(page).getByRole("button", { name: "Try again" });
  await expect(again).toBeVisible({ timeout: 15_000 });
  expect(await metAt(secret)).toBe("Loading");
  // Someone who administers nothing has this area too: the cover goes for them.
  overrides["GET /api/v1/me"] = { json: { ...ME, organization_admin: false } };
  await again.click();
  await expect(cover(page)).toHaveCount(0);
  await expect(secret).toBeVisible();
  overrides["GET /api/v1/me"] = OTHER;
  await comeBack(page);
  await expect(asOmar(page)).toBeVisible();
  await expect(secret).toHaveCount(0);
});

test("a page of a workspace with an unsaved change is loaded anew for another person, without a question", async ({
  page,
}) => {
  const overrides: Overrides = {};
  const asked = await withChange(page, overrides);
  overrides["GET /api/v1/me"] = OTHER;
  await comeBack(page);
  await expect(asOmar(page)).toBeVisible();
  await expect(title(page)).not.toHaveValue("Half done");
  expect(asked).toEqual([]);
});

test("a session that ended under the cover leads to sign-in, whatever is not saved", async ({ page }) => {
  const overrides: Overrides = {};
  const asked = await withChange(page, overrides);
  overrides["GET /api/v1/me"] = ENDED;
  await comeBack(page);
  await expect(page).toHaveURL(/\/login\?next=/);
  await expect(page.getByLabel("Email")).toBeVisible();
  expect(asked).toEqual([]);
});

test("a page that never learned whose it is shows nothing but that, and comes when the server says it", async ({
  page,
}) => {
  await page.clock.setFixedTime(new Date(NOW));
  const overrides: Overrides = { ...editPage(), "GET /api/v1/me": { status: 503, json: ERROR("unavailable") } };
  await stubApi(page, overrides);
  await page.goto(`${SALES_PAGE}/edit`);
  const again = page.getByRole("main").getByRole("button", { name: "Try again" });
  await expect(again).toBeVisible({ timeout: 15_000 });
  await expect(title(page)).toHaveCount(0);
  await page.evaluate(() => void (document.documentElement.dataset["before"] = "yes"));
  overrides["GET /api/v1/me"] = { json: ME };
  await again.click();
  await title(page).fill("Half done");
  // Known by now: for the same person nothing is loaded anew on the return.
  await comeBack(page);
  await expect(cover(page)).toHaveCount(0);
  await expect(title(page)).toHaveValue("Half done");
  await expect(page.locator("html[data-before]")).toHaveCount(1);
});

test("a sign-in told while the page waits for whose it is counts, not the older answer", async ({ context, page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, {});
  const late: (() => void)[] = [];
  let asked = 0;
  await page.route("**/api/v1/me", async (route) => {
    if (asked++) return route.fulfill(OTHER);
    await new Promise<void>((answer) => late.push(answer));
    return route.fulfill({ json: ME });
  });
  await page.goto("/me/tokens");
  await expect.poll(() => late.length).toBe(1);
  await expect(page.getByRole("heading", { level: 1 })).toHaveCount(0);
  const teller = await context.newPage();
  await stubApi(teller);
  await teller.goto("/login");
  await teller.evaluate(() => new BroadcastChannel("krishiv-person").postMessage(null));
  await expect(asOmar(page)).toBeVisible();
  for (const answer of late) answer();
  await stubs.settled();
  await expect(asOmar(page)).toBeVisible();
});

test("a session found ended in one tab takes the other one to sign-in", async ({ context, page }) => {
  const overrides: Overrides = {};
  const secret = await withSecret(page, overrides);
  const other = await context.newPage();
  const there = await stubApi(other, { "GET /api/v1/me": ENDED });
  overrides["GET /api/v1/me"] = ENDED;
  await other.goto("/w/acme/alerts");
  await expect(other).toHaveURL(/\/login\?next=/);
  await expect(page).toHaveURL(/\/login\?next=/);
  await expect(secret).toHaveCount(0);
  // Each tells it once: they do not keep asking each other.
  const asked = () => there.sent.filter((s) => s.path === "/api/v1/me").length;
  const before = asked();
  await other.waitForTimeout(500);
  expect(asked()).toBe(before);
});

/** What the tabs are told, as another tab hears it. */
async function listener(context: BrowserContext) {
  const tab = await context.newPage();
  await stubApi(tab);
  await tab.goto("/login");
  await tab.evaluate(() => {
    const heard: unknown[] = [];
    Object.assign(globalThis, { heard });
    new BroadcastChannel("krishiv-person").addEventListener("message", (e) => heard.push(e.data));
  });
  return () => tab.evaluate(() => (globalThis as unknown as { heard: unknown[] }).heard);
}

const PASSWORD = "not-a-real-password";
const BEGINS: [string, (page: Page) => Promise<void>][] = [
  [
    "a sign-in that must add a second step",
    async (page) => {
      await answerWith(page, "POST", "/api/v1/auth/password", { json: { state: "enrol" } });
      await page.goto("/login");
      await page.getByLabel("Email").fill("asha@example.com");
      await page.getByLabel("Password", { exact: true }).fill(PASSWORD);
      await page.getByRole("button", { name: "Sign in", exact: true }).click();
      await expect(page.getByRole("heading", { level: 1 })).toHaveText("Set up two-step sign-in");
    },
  ],
  [
    "an accepted invitation",
    async (page) => {
      await answerWith(page, "POST", "/api/v1/auth/invitations/c0de:accept", { json: { state: "enrol" } });
      await page.goto("/invite/c0de");
      await page.getByLabel("New password", { exact: true }).fill(PASSWORD);
      await page.getByRole("button", { name: "Set password and continue" }).click();
      await expect(page.locator("main")).toContainText("Step 2 of 3");
    },
  ],
  [
    "a setup",
    async (page) => {
      await page.route("**/api/v1/auth/setup/c0de", (route) => route.fulfill({ json: setupLink() }));
      await answerWith(page, "POST", "/api/v1/auth/setup", { json: { state: "enrol" } });
      await page.goto("/setup/c0de");
      await page.getByLabel("Organization name", { exact: true }).fill("Acme Data");
      await page.getByLabel("Your name").fill("Asha Rao");
      await page.getByLabel("Email").fill("asha@example.com");
      await page.getByLabel("Password", { exact: true }).fill(PASSWORD);
      await page.locator("form .k-btn--primary").click();
      await expect(page.locator(".auth-step")).toContainText("Step 2 of 3");
    },
  ],
  [
    "the page that adds a second step",
    async (page) => {
      await page.goto("/enrol");
      await expect(page.getByRole("heading", { level: 1 })).toHaveText("Set up two-step sign-in");
    },
  ],
  [
    "the return from an identity provider",
    async (page) => {
      // Not known yet who it is: that alone must not be waited for.
      await page.route("**/api/v1/me", () => {});
      await page.goto("/");
      await expect(page).toHaveURL(/\/w\/acme/);
    },
  ],
];
for (const [what, begin] of BEGINS) {
  test(`${what} is told to the other tabs`, async ({ context, page }) => {
    const heard = await listener(context);
    await stubApi(page);
    await begin(page);
    await expect.poll(heard).toContain(null);
  });
}
