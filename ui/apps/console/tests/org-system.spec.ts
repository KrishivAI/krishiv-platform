// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The System health page: each part with its state, figures and advice; that it reads again by itself; and that what
// could not be read is never shown as a number or as healthy.
import { expect, test, type Page } from "@playwright/test";
import { NOW, stubApi, SYSTEM_HEALTH, type Overrides } from "./stubs";

const PATH = "/api/v1/org/system/health";
const READ = `GET ${PATH}`;

async function open(page: Page, overrides: Overrides = {}) {
  await page.clock.install({ time: new Date(NOW) });
  const stubs = await stubApi(page, overrides);
  // The heading shows before any health figures: wait for the first health answer.
  const health = page.waitForResponse((r) => new URL(r.url()).pathname === PATH);
  await page.goto("/org/system");
  await health;
  await stubs.settled();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("System health");
  return { all: overrides, reads: () => stubs.sent.filter((s) => s.path === PATH).length };
}

const row = (page: Page, name: string) =>
  page.getByRole("row").filter({ has: page.getByRole("cell", { name, exact: true }) });
/** Opens the group of the checks that passed, which starts closed. */
const showPassed = (page: Page) => page.locator("summary", { hasText: "passed" }).click();
const refused = (code: string, status: number) => ({
  status,
  json: { error: { code, message: "refused", support_id: "stub-1" } },
});

test("each part has its state, its reason, its figures in their units and what to do", async ({ page }) => {
  await open(page);
  await expect(page.locator(".hl-overall")).toContainText("Something has failed. Not every part could be read.");
  // What needs a look comes first, failed before the rest; what passed is behind one line.
  await expect(page.getByRole("region", { name: "Checks to look at" }).locator("td.lead")).toHaveText([
    "Storage",
    "Signing key",
    "Records collector",
  ]);
  await expect(row(page, "Database")).toHaveCount(0);
  await showPassed(page);
  await expect(row(page, "Database")).toContainText("3 ms");
  await expect(row(page, "Database")).toContainText("2 of 20");
  await expect(row(page, "Storage")).toContainText("The storage folder cannot be written.");
  await expect(row(page, "Storage").locator("code").first()).toHaveText("KRISHIV_STORAGE_ROOT");
  await expect(row(page, "Signing key")).toContainText("12 days");
  await expect(row(page, "Records collector")).toContainText("Could not be read");
  await expect(row(page, "Records collector").locator("dl")).toHaveCount(0);
  await expect(row(page, "Disk")).toContainText("200 GiB");
  const version = page.getByRole("region", { name: "Version" });
  await expect(version).toContainText("0.2.0");
  await page.getByRole("button", { name: "Help: System health" }).click();
  await expect(page.getByText("This page does not look for updates.")).toBeVisible();
  await expect(page.getByRole("navigation").getByRole("link", { name: "System health" })).toHaveAttribute(
    "aria-current",
    "page",
  );
});

test("a part that fails shows within a minute, without a press", async ({ page }) => {
  const { all, reads } = await open(page);
  expect(reads()).toBe(1);
  all[READ] = {
    json: {
      ...SYSTEM_HEALTH,
      version: { platform: "0.2.0", release: "0.2" },
      parts: [{ part: "database", state: "failing", reason: "migrations_behind", fix: "run `platformd migrate`" }],
    },
  };
  await page.clock.runFor(31_000);
  await expect(row(page, "Database")).toContainText("The database schema is older than this release needs.");
  await expect(row(page, "Database").locator("code")).toHaveText("platformd migrate");
  await expect(page.locator("summary", { hasText: "passed" })).toHaveCount(0);
  await expect(page.getByRole("region", { name: "Version" })).toContainText("Could not be read");
});

test("without the database no part is shown, only the command to run on the machine", async ({ page }) => {
  const { all } = await open(page);
  await expect(row(page, "Storage")).toBeVisible();
  all[READ] = refused("unavailable", 503);
  await page.clock.runFor(60_000);
  await expect(page.getByText("Krishiv cannot reach its database")).toBeVisible();
  await expect(page.getByText("stub-1")).toBeVisible();
  await expect(
    page.getByText("in the install folder, this command says whether the install is ready, and prints the cause"),
  ).toBeVisible();
  await expect(page.getByText("docker compose exec platformd platformd status --json --form compose")).toBeVisible();
  await expect(page.locator(".hl-overall")).toHaveCount(0);
  await expect(page.getByRole("table")).toHaveCount(0);
  delete all[READ];
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(row(page, "Storage")).toBeVisible();
});

test("a later check that fails for another cause keeps the figures and says they may be old", async ({ page }) => {
  const { all } = await open(page);
  all[READ] = refused("internal", 500);
  await page.clock.runFor(60_000);
  await expect(page.getByText("these figures may be old")).toBeVisible();
  await showPassed(page);
  await expect(row(page, "Disk")).toContainText("200 GiB");
});

test("a first read that is refused shows the refusal and no state", async ({ page }) => {
  await open(page, { [READ]: refused("permission_denied", 403) });
  await expect(page.getByText("stub-1")).toBeVisible();
  await expect(page.locator(".hl-overall")).toHaveCount(0);
  await expect(page.getByText("platformd status")).toHaveCount(0);
});
