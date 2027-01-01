// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// My tokens: the list with workspaces, last use and expiry; New token sends name, one workspace and a 90-day end
// and shows the secret once; Revoke asks once, names the token and sends the DELETE.
import { expect, test, type Page } from "@playwright/test";
import { ME, nextPoll, NOW, runningClock, stubApi, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";

async function open(page: Page, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto("/me/tokens");
  await stubs.settled();
  return stubs;
}

test("the list shows each token's workspaces, last use and expiry, a near one as a warning", async ({ page }) => {
  await open(page);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("My tokens");
  await expect(
    page.getByRole("navigation", { name: "Your account" }).getByRole("link", { name: "My tokens" }),
  ).toHaveAttribute("aria-current", "page");
  const rows = page.getByRole("region", { name: "My tokens" }).getByRole("row");
  await expect(rows).toHaveCount(4);
  await expect(rows.nth(1).getByRole("cell")).toHaveText([
    "airflow-nightly kpat_9a1c…",
    "Read and run jobs, acme",
    /^Nov 28, 2026, .*, Airflow 3\.1$/,
    "in 4 days",
    "",
  ]);
  await expect(rows.nth(2).getByRole("cell").nth(1)).toHaveText("Read and write, every workspace");
  await expect(rows.nth(2).getByRole("cell").nth(3)).toHaveText("Jan 12, 2027");
  await expect(rows.nth(3).getByRole("cell").nth(0)).toContainText("krishiv login");
  await expect(rows.nth(3).getByRole("cell").nth(2)).toHaveText("Never");
  // What a laptop needs and the longest lifetime are in the title's help.
  await page.getByRole("button", { name: "Help: My tokens" }).click();
  const help = page.getByRole("dialog", { name: "Help: My tokens" });
  await expect(help).toContainText("Your laptop needs no token: run “krishiv login” there.");
  await expect(help).toContainText("Your admin allows tokens of up to 365 days.");
});

test("New token sends the name, the workspace and a 90-day end, then shows the secret once", async ({ page }) => {
  const stubs = await open(page);
  await page.getByRole("button", { name: "New token" }).click();
  await expect(page.getByLabel("Name")).toBeFocused();
  await expect(page.getByLabel("Expires after")).toHaveValue("90");
  await expect(page.getByLabel("Access", { exact: true })).toHaveValue("read");
  // A name is required, and said so before anything is sent.
  await page.getByRole("button", { name: "Create token" }).click();
  await expect(page.getByText("Enter a name.")).toBeVisible();
  expect(stubs.sent.some((s) => s.method === "POST")).toBe(false);

  await page.getByLabel("Name").fill("superset-prod");
  await page
    .getByRole("dialog", { name: "New token" })
    .getByLabel("Workspace", { exact: true })
    .selectOption({ label: "acme" });
  await page.getByRole("button", { name: "Create token" }).click();
  await expect(page.getByText('Token "superset-prod" created. Copy it now. It is shown only once.')).toBeVisible();
  await expect(page.getByLabel("The token's secret")).toHaveValue("kpat_org_example_example_example");
  const post = stubs.sent.find((s) => s.method === "POST" && s.path === "/api/v1/me/tokens");
  expect(post?.request.postDataJSON()).toEqual({
    name: "superset-prod",
    scope: "read",
    workspaces: ["ws_01jde6x3rgf8xsrbaebxn7q37a"],
    expires_at: new Date(Date.parse(NOW) + 90 * 86_400_000).toISOString(),
  });
  expect(post?.request.headers()["x-krishiv-csrf"]).toBe("1");
  // Done takes the secret off the page; it is never shown again.
  await page.getByRole("button", { name: "Done" }).click();
  await expect(page.getByLabel("The token's secret")).toHaveCount(0);
});

test("every workspace and the organization's longest send no workspaces and no end, with the chosen scope", async ({
  page,
}) => {
  const stubs = await open(page);
  await page.getByRole("button", { name: "New token" }).click();
  await page.getByLabel("Name").fill("ci");
  await page.getByLabel("Access", { exact: true }).selectOption({ label: "Read and run jobs" });
  await page.getByLabel("Expires after").selectOption({ label: "The longest your organization allows" });
  await page.getByRole("button", { name: "Create token" }).click();
  await expect(page.getByLabel("The token's secret")).toBeVisible();
  const post = stubs.sent.find((s) => s.method === "POST" && s.path === "/api/v1/me/tokens");
  expect(post?.request.postDataJSON()).toEqual({ name: "ci", scope: "run" });
});

test("the form offers no lifetime past the organization's longest", async ({ page }) => {
  await open(page, { "GET /api/v1/me": { json: { ...ME, max_token_lifetime_days: 60 } } });
  await page.getByRole("button", { name: "New token" }).click();
  await page.getByRole("button", { name: "Help: Expires after" }).click();
  await expect(page.getByRole("dialog", { name: "Help: Expires after" })).toContainText(
    "Your admin allows tokens of up to 60 days.",
  );
  await page.keyboard.press("Escape");
  await fitsEverywhere(page, page.getByRole("dialog", { name: "New token" }), { modal: true });
  await expect(page.getByLabel("Expires after").getByRole("option")).toHaveText([
    "7 days",
    "30 days",
    "The longest your organization allows",
  ]);
  // At 90 days or less the default is the organization's longest, which the server applies: no end is sent that a
  // browser clock ahead of the server could push past it.
  await expect(page.getByLabel("Expires after").locator("option:checked")).toHaveText(
    "The longest your organization allows",
  );
});

test("a refused create says why and keeps the form", async ({ page }) => {
  await open(page, {
    "POST /api/v1/me/tokens": {
      status: 400,
      json: {
        error: { code: "KRISHIV_INVALID_ARGUMENT", message: "expires_at is past the longest", support_id: "s-1" },
      },
    },
  });
  await page.getByRole("button", { name: "New token" }).click();
  await page.getByLabel("Name").fill("ci");
  await page.getByRole("button", { name: "Create token" }).click();
  await expect(page.getByText("The token was not created. expires_at is past the longest")).toBeVisible();
  await expect(page.getByLabel("Name")).toHaveValue("ci");
});

test("a refused create reads the organization's longest again, so a lowered one takes the choices away", async ({
  page,
}) => {
  const overrides: Overrides = {};
  await open(page, overrides);
  await page.getByRole("button", { name: "New token" }).click();
  await page.getByLabel("Name").fill("ci");
  // Another admin lowered the maximum to 30 days after `/me` was read; the server refuses the 90-day end.
  overrides["GET /api/v1/me"] = { json: { ...ME, max_token_lifetime_days: 30 } };
  overrides["POST /api/v1/me/tokens"] = {
    status: 400,
    json: { error: { code: "KRISHIV_INVALID_ARGUMENT", message: "expires_at is past the longest", support_id: "s-1" } },
  };
  await page.getByRole("button", { name: "Create token" }).click();
  await expect(page.getByLabel("Expires after").getByRole("option")).toHaveText([
    "7 days",
    "The longest your organization allows",
  ]);
  await expect(page.getByLabel("Name")).toHaveValue("ci");
});

const listReads = (stubs: Awaited<ReturnType<typeof open>>) =>
  stubs.sent.filter((s) => s.method === "GET" && s.path === "/api/v1/me/tokens").length;

/** Picks Revoke in a token's "…" menu. */
async function askRevoke(page: Page, token: string) {
  await page.getByRole("button", { name: `More actions: ${token}` }).click();
  await page.getByRole("menuitem", { name: "Revoke", exact: true }).click();
}

test("Revoke asks once, naming the token, then sends the DELETE", async ({ page }) => {
  const stubs = await open(page);
  await askRevoke(page, "old-notebook");
  const dialog = page.getByRole("dialog", { name: "Revoke old-notebook?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("Anything using it stops working at once.");
  const readsBefore = listReads(stubs);
  await dialog.getByRole("button", { name: "Revoke" }).click();
  await expect(page.getByText("old-notebook is revoked.")).toBeVisible();
  expect(stubs.sent.filter((s) => s.method === "DELETE").map((s) => s.path)).toEqual([
    "/api/v1/me/tokens/tok_01jde6x3rgf8xsrbaebxn7q34b",
  ]);
  // The list is read again after the revoke. The page sends that read after it shows the message, so wait for it.
  await expect.poll(() => listReads(stubs)).toBeGreaterThan(readsBefore);
});

test("no tokens: the empty state says what one is for", async ({ page }) => {
  await open(page, { "GET /api/v1/me/tokens": { json: { items: [] } } });
  await expect(page.getByRole("heading", { name: "No tokens" })).toBeVisible();
  await expect(page.getByText("Create one for a BI tool, a scheduler or an agent.")).toBeVisible();
});

test("a token revoked elsewhere leaves the open list at its next read", async ({ page }) => {
  const overrides: Overrides = {};
  await runningClock(page);
  const stubs = await stubApi(page, overrides);
  await page.goto("/me/tokens");
  await stubs.settled();
  const rows = page.getByRole("region", { name: "My tokens" }).getByRole("row");
  await expect(rows).toHaveCount(4);
  overrides["GET /api/v1/me/tokens"] = { json: { items: [] } };
  await nextPoll(page);
  await expect(page.getByRole("region", { name: "My tokens" }).getByText("airflow-nightly")).toHaveCount(0);
});
