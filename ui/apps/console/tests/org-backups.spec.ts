// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Backups on the System page: how the last ones went, the schedule saved with If-Match and what the server refuses of it,
// and "Back up now" with one key for one backup. On their own page: the backups made and why one failed, and the
// commands that restore.
import { expect, test, type Page } from "@playwright/test";
import { BACKUP_ASKED, BACKUP_SCHEDULE, BACKUPS, NOW, runningClock, stubApi, type Overrides } from "./stubs";

const CRON = "Cron";
const SCHEDULE = "/api/v1/org/system/backup-schedule";
const LIST = "/api/v1/org/system/backups";

async function open(page: Page, overrides: Overrides = {}, path = "/org/system/backups") {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}
type Stubs = Awaited<ReturnType<typeof open>>;

const refusal = (status: number, code: string, cls: string, message: string, hint?: string) => ({
  status,
  json: { error: { code, class: cls, message, hint, support_id: "stub-1" } },
});
const NOT_SET_UP = refusal(
  409,
  "conflict",
  "backup_not_set_up",
  "Backups are not set up on this install.",
  "Run `bin/krishiv-host backup init KIT_FILE` in the install folder on the host.",
);
const sent = (stubs: Stubs, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);
const form = (page: Page) => page.getByRole("dialog", { name: "Change the schedule" });
const field = (page: Page, name: string) => form(page).getByLabel(name, { exact: true });
const save = (page: Page) => form(page).getByRole("button", { name: "Save", exact: true });
const change = (page: Page) => page.getByRole("button", { name: "Change the schedule" });
/** The System page with the window that changes the schedule open. */
async function openSchedule(page: Page, overrides: Overrides = {}) {
  const stubs = await open(page, overrides, "/org/system");
  await change(page).click();
  await expect(form(page)).toBeVisible();
  return stubs;
}
const now = (page: Page) => page.getByRole("button", { name: "Back up now" });
const openRestore = (page: Page) => page.getByRole("link", { name: "Restore", exact: true }).click();
const row = (page: Page, text: string | RegExp) =>
  page.getByRole("main").getByRole("listitem").filter({ hasText: text });

test("System says how the last backups went and leads to them, and they lead back", async ({ page }) => {
  await open(page, {}, "/org/system");
  const last = row(page, "Last backup");
  await expect(last).toContainText("Yesterday at 2:00\u202fAM, 48.2 MB");
  await expect(last).toContainText("1 failed since");
  await expect(row(page, "Last test restore")).toContainText("November 26");
  await expect(row(page, "Last test restore")).toContainText("Passed");
  await expect(row(page, "Schedule")).toContainText("Every day at 2:00\u202fAM, 7 kept");
  await page.getByRole("link", { name: "Last test restore" }).click();
  await expect(page.getByText("Everything written since the backup is lost.")).toBeVisible();
  await page.goBack();
  await page.getByRole("link", { name: "Last backup" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Backups");
  await page.getByRole("main").getByRole("link", { name: "System" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("System");
});

test("a failed backup is said with its cause, and that the data is safe", async ({ page }) => {
  const full = { ...BACKUPS[0]!, reason: "disk_full" };
  await open(page, { [`GET ${LIST}`]: { json: { items: [full, ...BACKUPS.slice(1)] } } }, "/org/system");
  const said = page
    .locator("section")
    .filter({ has: page.getByRole("heading", { name: "No backup since November 27" }) });
  await expect(said).toContainText("Make room, then back up now. Your data is safe.");
  await said.getByText("Details for support").click();
  await expect(said).toContainText(full.id);
});

test("a schedule is saved with the version read, and the page shows it", async ({ page }) => {
  const stubs = await openSchedule(page);
  await expect(form(page)).toContainText("Next backup:");
  await expect(form(page)).toContainText("Lost if this machine is lost.");
  await expect(field(page, "How often")).toHaveValue("daily");
  await field(page, "How often").selectOption("weekly");
  await field(page, "Day of the week").selectOption("1");
  await field(page, "Time").fill("01:30");
  await field(page, "Time zone").selectOption("Asia/Tokyo");
  await field(page, "Backups to keep").fill("14");
  await field(page, "Where backups are kept").selectOption("offsite");
  await expect(form(page)).not.toContainText("Lost if this machine is lost.");
  await save(page).click();
  await expect(form(page)).toHaveCount(0);
  await expect(change(page)).toBeFocused();
  await expect(row(page, "Schedule")).toContainText("Every Monday at 1:30\u202fAM (Asia/Tokyo), 14 kept");
  const [put, ...more] = sent(stubs, "PUT", SCHEDULE);
  expect(more).toEqual([]);
  expect(put?.request.postDataJSON()).toEqual({
    enabled: true,
    cron: "30 1 * * 1",
    timezone: "Asia/Tokyo",
    keep: 14,
    target: "offsite",
  });
  expect(await put?.request.headerValue("If-Match")).toBe(`"${BACKUP_SCHEDULE.version}"`);
});

test("nothing is sent when nothing was changed", async ({ page }) => {
  const stubs = await openSchedule(page);
  await save(page).click();
  await expect(form(page)).toHaveCount(0);
  expect(sent(stubs, "PUT", SCHEDULE)).toEqual([]);
});

test("what cannot be a schedule is refused at its field, and nothing is sent", async ({ page }) => {
  const stubs = await openSchedule(page);
  await field(page, "Backups to keep").fill("91");
  await save(page).click();
  await expect(field(page, "Backups to keep")).toBeFocused();
  await expect(form(page)).toContainText("Write a whole number from 1 to 90.");
  await field(page, "How often").selectOption("cron");
  await field(page, CRON).fill(" ");
  await save(page).click();
  await expect(field(page, CRON)).toBeFocused();
  await form(page).getByRole("button", { name: "Cancel" }).click();
  await expect(form(page)).toHaveCount(0);
  expect(sent(stubs, "PUT", SCHEDULE)).toEqual([]);
});

test("the server's refusal stands at the field it is about", async ({ page }) => {
  await openSchedule(page, {
    [`PUT ${SCHEDULE}`]: [
      refusal(422, "unprocessable", "invalid_schedule", "Two backups are at least one hour apart.", "Change `cron`."),
      refusal(422, "unprocessable", "backup_target_unknown", "The host's settings name no such backup target."),
    ],
  });
  await field(page, "How often").selectOption("cron");
  const cron = field(page, CRON);
  await cron.fill("* * * * *");
  await save(page).click();
  await expect(cron).toBeFocused();
  await expect(cron).toHaveAccessibleDescription(/Two backups are at least one hour apart/);
  await cron.fill("0 4 * * *");
  await save(page).click();
  await expect(field(page, "Where backups are kept")).toBeFocused();
});

test("a change by someone else is said, what was typed stays, and the next save replaces theirs", async ({ page }) => {
  const theirs = { ...BACKUP_SCHEDULE, keep: 30, version: 9 };
  const stubs = await openSchedule(page, {
    [`GET ${SCHEDULE}`]: [{ json: BACKUP_SCHEDULE }, { json: theirs }],
    [`PUT ${SCHEDULE}`]: [
      refusal(412, "conflict", "conflict", "changed"),
      { json: { ...theirs, cron: "0 5 * * *", version: 10 } },
    ],
  });
  await field(page, "Time").fill("05:00");
  await save(page).click();
  await expect(form(page).getByRole("alert")).toContainText("“0 2 * * *” in UTC, 30 kept");
  await expect(field(page, "Time")).toHaveValue("05:00");
  await save(page).click();
  await expect(form(page)).toHaveCount(0);
  await expect(row(page, "Schedule")).toContainText("Every day at 5:00\u202fAM, 30 kept");
  expect(await sent(stubs, "PUT", SCHEDULE)[1]?.request.headerValue("If-Match")).toBe('"9"');
});

test("where backups were never set up the page says what to run, and so does the refusal", async ({ page }) => {
  await open(
    page,
    {
      [`GET ${SCHEDULE}`]: { json: { ...BACKUP_SCHEDULE, enabled: false, next_at: null } },
      [`GET ${LIST}`]: { json: { items: [] } },
      [`PUT ${SCHEDULE}`]: NOT_SET_UP,
    },
    "/org/system",
  );
  await expect(row(page, "Last backup")).toContainText("None yet");
  await expect(row(page, "Last test restore")).toHaveCount(0);
  await expect(row(page, "Schedule")).toContainText("Off, 7 kept");
  await expect(page.getByText("bin/krishiv-host backup init KIT_FILE")).toBeVisible();
  await change(page).click();
  await field(page, "Make backups on a schedule").check();
  await save(page).click();
  const alert = form(page).getByRole("alert");
  await expect(alert).toContainText("Backups are not set up on this install.");
  await expect(alert.locator("code")).toHaveText("bin/krishiv-host backup init KIT_FILE");
  await expect(field(page, "Make backups on a schedule")).toBeChecked();
});

test("without a backup the list says what to run, and the restore command has no id", async ({ page }) => {
  await open(page, { [`GET ${LIST}`]: { json: { items: [] } } });
  await expect(page.getByText("No backup has been made yet.")).toBeVisible();
  await expect(page.getByText("bin/krishiv-host backup init KIT_FILE")).toBeVisible();
  await openRestore(page);
  await expect(page.getByText("bin/krishiv-host restore BACKUP_ID --kit KIT_FILE", { exact: true })).toBeVisible();
});

test("a due time that has passed is not called the next backup", async ({ page }) => {
  await openSchedule(page, { [`GET ${SCHEDULE}`]: { json: { ...BACKUP_SCHEDULE, next_at: "2026-11-28T02:00:00Z" } } });
  await expect(form(page)).toContainText("A backup was due at");
  await expect(form(page)).not.toContainText("Next backup:");
});

test("each backup has why it failed, or its size, how long it took and when a restore was tried", async ({ page }) => {
  await open(page);
  const rows = page.getByRole("list", { name: "Backups" }).getByRole("listitem");
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(0)).toContainText("Failed");
  await expect(rows.nth(0)).toContainText("could not be reached");
  await expect(rows.nth(1)).toContainText("48.2 MB");
  await expect(rows.nth(1)).toContainText("took");
  await expect(rows.nth(1)).not.toContainText("test restore");
  await expect(rows.nth(2)).toContainText("Before an upgrade, offsite");
  await expect(rows.nth(2)).toContainText("test restore Nov 26");
});

test("older backups are read a page at a time", async ({ page }) => {
  const stubs = await open(page, {
    [`GET ${LIST}`]: [
      { json: { items: BACKUPS.slice(0, 1), next_page_token: "p2" } },
      { json: { items: BACKUPS.slice(1) } },
    ],
  });
  await openRestore(page);
  await expect(page.getByText("bin/krishiv-host restore BACKUP_ID --kit KIT_FILE", { exact: true })).toBeVisible();
  await page.goBack();
  await page.getByRole("button", { name: "Show more backups" }).click();
  await expect(row(page, "Before an upgrade")).toBeVisible();
  await expect(page.getByRole("button", { name: "Show more backups" })).toHaveCount(0);
  expect(new URL(sent(stubs, "GET", LIST)[1]!.request.url()).searchParams.get("page_token")).toBe("p2");
});

test("Back up now asks once, and the page follows the backup until it ends", async ({ page }) => {
  await runningClock(page);
  const at = (state: string, more = {}) => ({ json: { items: [{ ...BACKUP_ASKED, state, ...more }, ...BACKUPS] } });
  const stubs = await stubApi(page, {
    [`GET ${LIST}`]: [{ json: { items: BACKUPS } }, at("queued"), at("running"), at("complete", { size_bytes: 1024 })],
  });
  await page.goto("/org/system");
  await stubs.settled();
  await now(page).click();
  await expect(page.getByRole("status").filter({ hasText: "The backup is asked for." })).toBeVisible();
  await expect(now(page)).toBeFocused();
  const mine = row(page, "Last backup");
  await expect(mine).toContainText("Waiting");
  await page.clock.fastForward(5_100);
  await expect(mine).toContainText("Running");
  await page.clock.fastForward(5_100);
  await expect(mine).toContainText("1 kB");
  await expect(mine).not.toContainText("failed");
  await mine.getByRole("link").click();
  await openRestore(page);
  await expect(
    page.getByText(`bin/krishiv-host restore ${BACKUP_ASKED.id} --kit KIT_FILE`, { exact: true }),
  ).toBeVisible();
  expect(sent(stubs, "POST", LIST)).toHaveLength(1);
});

test("a second try after no answer sends the same key, and the next backup another", async ({ page }) => {
  const unavailable = refusal(503, "unavailable", "unavailable", "Try again.");
  const accepted = { status: 202, json: BACKUP_ASKED };
  const stubs = await open(page, { [`POST ${LIST}`]: [unavailable, accepted, accepted] }, "/org/system");
  const posts = () => sent(stubs, "POST", LIST);
  await now(page).click();
  await expect(page.getByRole("alert")).toContainText("No backup was asked for: Try again.");
  await now(page).click();
  await expect(page.getByText("The backup is asked for.")).toBeVisible();
  await expect(page.getByRole("alert")).toHaveCount(0);
  await now(page).click();
  await expect.poll(() => posts().length).toBe(3);
  const keys = await Promise.all(posts().map((p) => p.request.headerValue("Idempotency-Key")));
  expect(keys[0]).toBeTruthy();
  expect(keys[1]).toBe(keys[0]);
  expect(keys[2]).not.toBe(keys[0]);
});

test("Back up now says when one runs already, and when the host has to do something first", async ({ page }) => {
  const answers = [refusal(409, "conflict", "backup_running", "A backup is already waiting or running."), NOT_SET_UP];
  await open(page, { [`POST ${LIST}`]: answers }, "/org/system");
  await now(page).click();
  await expect(page.getByRole("alert")).toHaveText("A backup is already waiting or running.");
  await now(page).click();
  await expect(page.getByRole("alert")).toContainText("Backups are not set up on this install.");
  await expect(page.getByRole("alert").locator("code")).toHaveText("bin/krishiv-host backup init KIT_FILE");
});

test("the restore command names the newest complete backup or the one chosen, and is copied, never run", async ({
  page,
}) => {
  await page.addInitScript(() => {
    const copied: string[] = [];
    Object.assign(window, { copied });
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText: (t: string) => (copied.push(t), Promise.resolve()) },
    });
  });
  await open(page, {}, "/org/system/backups?tab=restore");
  await expect(page.getByText("Everything written since the backup is lost.")).toBeVisible();
  await expect(page.getByText("Without the kit nobody can open a backup.")).toBeVisible();
  await expect(now(page)).toHaveCount(0);
  const command = `bin/krishiv-host restore ${BACKUPS[1]!.id} --kit KIT_FILE`;
  await expect(page.getByText(command, { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Copy the command that tries a restore" }).click();
  await page.getByRole("button", { name: "Copy the command that restores" }).click();
  await page.getByRole("button", { name: "Copy the command that keeps the restored install" }).click();
  await page.getByRole("button", { name: "Copy the command that goes back" }).click();
  await expect
    .poll(() => page.evaluate(() => (window as unknown as { copied: string[] }).copied))
    .toEqual([`${command} --dry-run`, command, "bin/krishiv-host restore release", "bin/krishiv-host restore --undo"]);
  await expect(page.getByRole("button", { name: /^Restore/ })).toHaveCount(0);
  await page.getByLabel("Backup", { exact: true }).selectOption(BACKUPS[2]!.id);
  await expect(
    page.getByText(`bin/krishiv-host restore ${BACKUPS[2]!.id} --kit KIT_FILE`, { exact: true }),
  ).toBeVisible();
});
