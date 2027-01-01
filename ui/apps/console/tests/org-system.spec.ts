// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The System page: what is wrong with what to do, a row for each part, the backups and the version; that it reads again
// by itself; and that what could not be read is never shown as a number or as healthy.
import { expect, test, type Page } from "@playwright/test";
import { ALL_WORKSPACES, BACKUPS, COMPUTES, NOW, ONE_WORKSPACE, stubApi, SYSTEM_HEALTH, type Overrides } from "./stubs";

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
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("System");
  return { all: overrides, reads: () => stubs.sent.filter((s) => s.path === PATH).length };
}

/** The word that all is well: "Everything works, checked at …" or "Krishiv and the computes in acme work, checked at …". */
const WELL = /work.*, checked at/;
const part = (page: Page, name: string) => page.getByRole("region", { name, exact: true });
const row = (page: Page, name: string) => page.getByRole("main").getByRole("listitem").filter({ hasText: name });
/** The box about what is wrong. */
const problem = (page: Page, title: string) =>
  page.locator("section").filter({ has: page.getByRole("heading", { level: 2, name: title, exact: true }) });
const refused = (code: string, status: number) => ({
  status,
  json: { error: { code, message: "refused", support_id: "stub-1" } },
});

const well = (item: (typeof SYSTEM_HEALTH.parts)[number]) => {
  const { part, counts } = item;
  if (part === "collector") return item;
  return {
    part,
    state: "ok",
    ...(part === "signing_key" ? { counts: { seconds_left: 5_184_000 } } : counts && { counts }),
  };
};
const ALL_WELL: Overrides = {
  [READ]: { json: { ...SYSTEM_HEALTH, parts: SYSTEM_HEALTH.parts.map(well) } },
  "GET /api/v1/org/system/backups": { json: { items: BACKUPS.slice(1) } },
};

test("what is wrong comes first with what to do; then each part with one figure", async ({ page }) => {
  await open(page);
  const main = page.getByRole("main");
  await expect(main.getByText(WELL)).toHaveCount(0);
  await expect(main.getByRole("heading", { level: 2 })).toHaveText([
    "No backup since November 27",
    "The storage folder cannot be written",
    "The signing key ends soon and was not renewed yet",
    "Health",
    "Backups",
    "Version",
  ]);
  const storage = problem(page, "The storage folder cannot be written");
  await expect(storage).toContainText("Let Krishiv write to the storage folder again.");
  // The server's own words, with its settings and commands, are for the support.
  await expect(storage.getByText("KRISHIV_STORAGE_ROOT")).toBeHidden();
  await expect(storage.getByText("not_writable")).toBeHidden();
  await storage.getByText("Details for support").click();
  await expect(storage.getByText("failing, not_writable")).toBeVisible();
  await expect(storage.getByText("KRISHIV_STORAGE_ROOT")).toBeVisible();
  const health = part(page, "Health");
  await expect(health.getByRole("listitem")).toHaveCount(4);
  await expect(row(page, "Database")).toContainText("Answers in 3 ms");
  await expect(row(page, "Storage")).toContainText("215 GB free, 43%");
  await expect(row(page, "Storage")).toContainText("Failing");
  await expect(row(page, "Signing key")).toContainText("Ends in 12 days");
  // Not running is not a fault of the install.
  await expect(main.getByText("Records collector")).toHaveCount(0);
  const version = part(page, "Version");
  await expect(version).toContainText("Krishiv 0.2");
  await expect(version).toContainText("Installed November 2");
  await version.getByText("Details for support").click();
  await expect(version).toContainText("0.2.0");
  await page.getByRole("button", { name: "Help: System" }).click();
  await expect(page.getByText("This page does not look for updates.")).toBeVisible();
  await expect(page.getByRole("navigation").getByRole("link", { name: "Settings" })).toHaveAttribute(
    "aria-current",
    "page",
  );
});

test("when all is well it says so, and nothing else stands above the rows", async ({ page }) => {
  await open(page, { ...ALL_WELL, ...ONE_WORKSPACE });
  await expect(page.getByText(/^Everything works, checked at 5:40\sPM$/)).toBeVisible();
  await expect(page.getByRole("heading", { level: 2 })).toHaveText(["Health", "Backups", "Version"]);
  await expect(row(page, "Signing key")).toContainText("Renews by itself on December 28");
  await expect(row(page, "Computes").getByRole("link")).toHaveAttribute("href", /\/computes$/);
});

test("computes that could not be read are not said to work", async ({ page }) => {
  await open(page, {
    ...ALL_WELL,
    "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes": refused("internal", 500),
  });
  await expect(row(page, "Computes")).toContainText("Could not be read");
  await expect(page.getByText(WELL)).toHaveCount(0);
});

test("a compute that fails while the page is open ends the word that everything works", async ({ page }) => {
  const all: Overrides = { ...ALL_WELL };
  await open(page, all);
  await expect(page.getByText(WELL)).toBeVisible();
  all["GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes"] = {
    json: { items: COMPUTES.items.map((c) => ({ ...c, state: "failed" })) },
  };
  await page.clock.runFor(31_000);
  await expect(row(page, "Computes")).toContainText("not working");
  await expect(page.getByText(WELL)).toHaveCount(0);
});

test("computes whose later read fails are not said to work from the answer before", async ({ page }) => {
  const all: Overrides = { ...ALL_WELL };
  await open(page, all);
  await expect(page.getByText(WELL)).toBeVisible();
  await expect(row(page, "Computes")).not.toContainText("Could not be read");
  all["GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes"] = refused("internal", 500);
  // The next read, and the two more tries it gets.
  await page.clock.runFor(31_000);
  await page.clock.runFor(10_000);
  await expect(row(page, "Computes")).toContainText("Could not be read");
  await expect(page.getByText(WELL)).toHaveCount(0);
});

test("with several workspaces it says whose computes work", async ({ page }) => {
  await open(page, { ...ALL_WELL, ...ALL_WORKSPACES });
  await expect(page.getByText(/^Krishiv and the computes in acme work, checked at 5:40\sPM$/)).toBeVisible();
});

test("while older backups are not read, only the newest are said to have failed", async ({ page }) => {
  await open(page, {
    ...ALL_WELL,
    "GET /api/v1/org/system/backups": { json: { items: BACKUPS.slice(0, 1), next_page_token: "p2" } },
  });
  await expect(part(page, "Backups").getByRole("listitem").first()).toContainText("The newest one did not work");
  await expect(part(page, "Backups").getByText("None yet")).toHaveCount(0);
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
  const said = problem(page, "The database schema is older than this release needs");
  await expect(said).toContainText("Finish it on the machine that runs Krishiv.");
  await expect(row(page, "Database")).toContainText("Failing");
  await part(page, "Version").getByText("Details for support").click();
  await expect(part(page, "Version")).toContainText("Could not be read");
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
  await expect(part(page, "Health")).toHaveCount(0);
  await expect(part(page, "Backups")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Back up now" })).toHaveCount(0);
  delete all[READ];
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(row(page, "Storage")).toBeVisible();
});

test("a later check that fails for another cause keeps the figures and says they may be old", async ({ page }) => {
  const { all } = await open(page, { ...ALL_WELL });
  all[READ] = refused("internal", 500);
  await page.clock.runFor(60_000);
  await expect(page.getByText("these figures may be old")).toBeVisible();
  await expect(page.getByText(WELL)).toHaveCount(0);
  await expect(row(page, "Storage")).toContainText("215 GB");
});

test("a first read that is refused shows the refusal and no state", async ({ page }) => {
  await open(page, { [READ]: refused("permission_denied", 403) });
  await expect(page.getByText("stub-1")).toBeVisible();
  await expect(part(page, "Health")).toHaveCount(0);
  await expect(page.getByText("platformd status")).toHaveCount(0);
});
