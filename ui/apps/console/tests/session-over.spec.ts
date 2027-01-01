// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A page with unsaved changes does not hold the person once the session is over: what it shows would stay for whoever
// is next.
import { expect, test, type Page } from "@playwright/test";
import { editPage, SALES_PAGE } from "./dashboards-stubs";
import { NOW, stubApi, type Overrides } from "./stubs";

const PIPELINE = "/w/acme/pipelines/pl_orders/edit";

async function removeAbout(page: Page) {
  await page.getByRole("button", { name: "Remove: About", exact: true }).click();
}
const PAGES: { what: string; path: string; change: (page: Page) => Promise<void> }[] = [
  { what: "a dashboard being changed", path: `${SALES_PAGE}?change=1`, change: removeAbout },
  {
    what: "a dashboard in the editor",
    path: `${SALES_PAGE}/edit`,
    change: async (page) => {
      await page.getByRole("complementary", { name: "Dashboard settings" }).getByLabel("Title").fill("Mine");
    },
  },
  {
    what: "a pipeline's files",
    path: PIPELINE,
    change: async (page) => {
      await page.getByRole("region", { name: "Files", exact: true }).getByText("orders.sql").click();
      await page.getByRole("textbox", { name: "Text of sql/orders.sql" }).click();
      await page.keyboard.type("-- mine");
    },
  },
];

async function open(page: Page, path: string, change: (page: Page) => Promise<void>) {
  const overrides: Overrides = path === PIPELINE ? {} : editPage();
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  await change(page);
  return overrides;
}

for (const { what, path, change } of PAGES) {
  test(`${what}: signing out asks once, before the session ends, and then nothing holds the page`, async ({ page }) => {
    await open(page, path, change);
    const calls: string[] = [];
    page.on("request", (r) => {
      if (r.url().endsWith("/auth/sign-out")) calls.push("sign-out");
    });
    let answer = false;
    page.on("dialog", (dialog) => {
      calls.push(dialog.type());
      void (answer ? dialog.accept() : dialog.dismiss());
    });
    const signOut = page.getByRole("menuitem", { name: "Sign out", exact: true });
    const at = page.url();
    await page.getByRole("button", { name: /^Signed in as Asha Rao/ }).click();
    await signOut.click();
    await expect.poll(() => calls).toEqual(["confirm"]);
    expect(page.url()).toBe(at);
    // The menu is still open.
    answer = true;
    await signOut.click();
    await expect(page).toHaveURL(/\/login$/);
    expect(calls).toEqual(["confirm", "confirm", "sign-out"]);
  });

  test(`${what}: a session that ended opens the sign-in page without a question`, async ({ page }) => {
    const overrides = await open(page, path, change);
    overrides["PATCH /api/v1/me"] = {
      status: 401,
      json: { error: { code: "KRISHIV_UNAUTHENTICATED", message: "signed out", support_id: "s-401" } },
    };
    overrides["GET /api/v1/me"] = overrides["PATCH /api/v1/me"];
    await page.getByRole("button", { name: /^Signed in as Asha Rao/ }).click();
    await page.getByRole("menuitemradio", { name: "Dark", exact: true }).click();
    await expect(page).toHaveURL(/\/login\?next=/);
    await expect(page.getByRole("dialog", { name: "Leave without saving?" })).toHaveCount(0);
  });
}
