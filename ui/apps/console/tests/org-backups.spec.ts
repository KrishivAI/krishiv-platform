// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Backups page: the schedule saved with If-Match and what the server refuses of it, the backups made and why one
// failed, "Back up now" with one key for one backup, and the commands that restore.
import { expect, test, type Page } from "@playwright/test";
import { BACKUPS_SERVED } from "../src/lib/org/served";
import { BACKUP_ASKED, BACKUP_SCHEDULE, BACKUPS, NOW, runningClock, stubApi, type Overrides } from "./stubs";

const SCHEDULE = "/api/v1/org/system/backup-schedule";
const LIST = "/api/v1/org/system/backups";

/** The page is the console's not-found page until the server and the host have what it needs (BKP-1). */
const pageTest = BACKUPS_SERVED ? test : test.skip;

async function open(page: Page, overrides: Overrides = {}, search = "") {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(`/org/system/backups${search}`);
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
  "Run `krishiv-host backup init` on the host.",
);
const sent = (stubs: Stubs, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);
const form = (page: Page) => page.getByRole("form", { name: "Backup schedule" });
const field = (page: Page, name: string) => form(page).getByLabel(name, { exact: true });
const save = (page: Page) => page.getByRole("button", { name: "Save changes" });
const saved = (page: Page) => page.getByRole("status").filter({ hasText: "Saved." });
const now = (page: Page) => page.getByRole("button", { name: "Back up now" });
const openRestore = (page: Page) => page.getByRole("link", { name: "Restore", exact: true }).click();
const row = (page: Page, id: string) => page.getByRole("row").filter({ hasText: id });

test("while the release has no backups, System health does not lead to the page, which is not found", async ({
  page,
}) => {
  test.skip(BACKUPS_SERVED, "backups are served");
  const stubs = await stubApi(page);
  await page.goto("/org/system");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("System health");
  await expect(page.getByRole("region", { name: "Checks to look at" })).toBeVisible();
  await expect(page.getByRole("link", { name: "Backups" })).toHaveCount(0);
  await page.goto("/org/system/backups");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Not found");
  await stubs.settled();
  expect(stubs.sent.filter((s) => s.path.startsWith(SCHEDULE) || s.path.startsWith(LIST))).toEqual([]);
});

pageTest("System health leads to the page, which leads back", async ({ page }) => {
  await stubApi(page);
  await page.goto("/org/system");
  await page.getByRole("link", { name: "Backups" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Backups");
  await page.getByRole("main").getByRole("link", { name: "System health" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("System health");
});

pageTest("a schedule is saved with the version read, and the result takes the focus", async ({ page }) => {
  const stubs = await open(page);
  await expect(form(page)).toContainText("Next backup:");
  await expect(form(page)).toContainText("Lost if this machine is lost.");
  await expect(save(page)).toHaveCount(0);
  await field(page, "When, as a cron expression").fill(" 30 1 * * 1 ");
  await field(page, "Time zone").selectOption("Asia/Tokyo");
  await field(page, "Backups to keep").fill("14");
  await field(page, "Where backups are kept").selectOption("offsite");
  await expect(form(page)).not.toContainText("Lost if this machine is lost.");
  await save(page).click();
  await expect(saved(page)).toBeFocused();
  await expect(save(page)).toHaveCount(0);
  await expect(field(page, "Backups to keep")).toHaveValue("14");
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

pageTest("what cannot be a schedule is refused at its field, and nothing is sent", async ({ page }) => {
  const stubs = await open(page);
  await field(page, "Backups to keep").fill("91");
  await save(page).click();
  await expect(field(page, "Backups to keep")).toBeFocused();
  await expect(form(page)).toContainText("Write a whole number from 1 to 90.");
  await field(page, "When, as a cron expression").fill(" ");
  await save(page).click();
  await expect(field(page, "When, as a cron expression")).toBeFocused();
  await page.getByRole("button", { name: "Discard" }).click();
  await expect(field(page, "Backups to keep")).toHaveValue("7");
  await expect(field(page, "When, as a cron expression")).toBeFocused();
  await expect(save(page)).toHaveCount(0);
  expect(sent(stubs, "PUT", SCHEDULE)).toEqual([]);
});

pageTest("the server's refusal stands at the field it is about", async ({ page }) => {
  await open(page, {
    [`PUT ${SCHEDULE}`]: [
      refusal(422, "unprocessable", "invalid_schedule", "Two backups are at least one hour apart.", "Change `cron`."),
      refusal(422, "unprocessable", "backup_target_unknown", "The host's settings name no such backup target."),
    ],
  });
  const cron = field(page, "When, as a cron expression");
  await cron.fill("* * * * *");
  await save(page).click();
  await expect(cron).toBeFocused();
  await expect(cron).toHaveAccessibleDescription(/Two backups are at least one hour apart/);
  await cron.fill("0 4 * * *");
  await save(page).click();
  await expect(field(page, "Where backups are kept")).toBeFocused();
});

pageTest(
  "a change by someone else is said, what was typed stays, and the next save replaces theirs",
  async ({ page }) => {
    const theirs = { ...BACKUP_SCHEDULE, keep: 30, version: 9 };
    const stubs = await open(page, {
      [`GET ${SCHEDULE}`]: [{ json: BACKUP_SCHEDULE }, { json: theirs }],
      [`PUT ${SCHEDULE}`]: [
        refusal(412, "conflict", "conflict", "changed"),
        { json: { ...theirs, cron: "0 5 * * *", version: 10 } },
      ],
    });
    await field(page, "When, as a cron expression").fill("0 5 * * *");
    await save(page).click();
    await expect(form(page).getByRole("alert")).toContainText("“0 2 * * *” in UTC, 30 kept");
    await expect(field(page, "When, as a cron expression")).toHaveValue("0 5 * * *");
    await save(page).click();
    await expect(saved(page)).toBeFocused();
    expect(await sent(stubs, "PUT", SCHEDULE)[1]?.request.headerValue("If-Match")).toBe('"9"');
  },
);

pageTest("turning the schedule on where backups were never set up says what to run", async ({ page }) => {
  await open(page, {
    [`GET ${SCHEDULE}`]: { json: { ...BACKUP_SCHEDULE, enabled: false, next_at: null } },
    [`GET ${LIST}`]: { json: { items: [] } },
    [`PUT ${SCHEDULE}`]: NOT_SET_UP,
  });
  await expect(page.getByText("No backup has been made yet.")).toBeVisible();
  await expect(page.getByText("krishiv-host backup init KIT_FILE")).toBeVisible();
  await field(page, "Make backups on a schedule").check();
  await save(page).click();
  const alert = form(page).getByRole("alert");
  await expect(alert).toContainText("Backups are not set up on this install.");
  await expect(alert.locator("code")).toHaveText("krishiv-host backup init");
  await expect(field(page, "Make backups on a schedule")).toBeChecked();
  await openRestore(page);
  await expect(page.getByText("krishiv-host restore BACKUP_ID --kit KIT_FILE", { exact: true })).toBeVisible();
  await page.getByRole("link", { name: "Backups", exact: true }).last().click();
  await expect(field(page, "Make backups on a schedule")).toBeChecked();
});

pageTest("a due time that has passed is not called the next backup", async ({ page }) => {
  await open(page, { [`GET ${SCHEDULE}`]: { json: { ...BACKUP_SCHEDULE, next_at: "2026-11-28T02:00:00Z" } } });
  await expect(form(page)).toContainText("A backup was due at");
  await expect(form(page)).not.toContainText("Next backup:");
});

pageTest("each backup has its state, why it failed, its size and how long it took", async ({ page }) => {
  await open(page);
  const [failed, done, tried] = BACKUPS.map((b) => row(page, b.id));
  await expect(failed!).toContainText("Failed");
  await expect(failed!).toContainText("could not be reached");
  await expect(done!).toContainText("Complete");
  await expect(done!).toContainText("46 MiB");
  await expect(done!).toContainText("Not tried");
  await expect(tried!).toContainText("Before an upgrade");
  await expect(tried!).toContainText("offsite");
  await expect(tried!).not.toContainText("Not tried");
});

pageTest("older backups are read a page at a time", async ({ page }) => {
  const stubs = await open(page, {
    [`GET ${LIST}`]: [
      { json: { items: BACKUPS.slice(0, 1), next_page_token: "p2" } },
      { json: { items: BACKUPS.slice(1) } },
    ],
  });
  await openRestore(page);
  await expect(page.getByText("krishiv-host restore BACKUP_ID --kit KIT_FILE", { exact: true })).toBeVisible();
  await page.goBack();
  await page.getByRole("button", { name: "Show more backups" }).click();
  await expect(row(page, BACKUPS[2]!.id)).toBeVisible();
  await expect(page.getByRole("button", { name: "Show more backups" })).toHaveCount(0);
  expect(new URL(sent(stubs, "GET", LIST)[1]!.request.url()).searchParams.get("page_token")).toBe("p2");
});

pageTest("Back up now asks once, and the list follows the backup until it ends", async ({ page }) => {
  await runningClock(page);
  const at = (state: string, more = {}) => ({ json: { items: [{ ...BACKUP_ASKED, state, ...more }, ...BACKUPS] } });
  const stubs = await stubApi(page, {
    [`GET ${LIST}`]: [{ json: { items: BACKUPS } }, at("queued"), at("running"), at("complete", { size_bytes: 1024 })],
  });
  await page.goto("/org/system/backups");
  await stubs.settled();
  await now(page).click();
  await expect(page.getByRole("status").filter({ hasText: "The backup is asked for." })).toBeVisible();
  await expect(now(page)).toBeFocused();
  const mine = row(page, BACKUP_ASKED.id);
  await expect(mine).toContainText("Waiting");
  await page.clock.fastForward(5_100);
  await expect(mine).toContainText("Running");
  await page.clock.fastForward(5_100);
  await expect(mine).toContainText("Complete");
  await openRestore(page);
  await expect(page.getByText(`krishiv-host restore ${BACKUP_ASKED.id} --kit KIT_FILE`, { exact: true })).toBeVisible();
  expect(sent(stubs, "POST", LIST)).toHaveLength(1);
});

pageTest("a second try after no answer sends the same key, and the next backup another", async ({ page }) => {
  const unavailable = refusal(503, "unavailable", "unavailable", "Try again.");
  const accepted = { status: 202, json: BACKUP_ASKED };
  const stubs = await open(page, { [`POST ${LIST}`]: [unavailable, accepted, accepted] });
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

pageTest("Back up now says when one runs already, and when the host has to do something first", async ({ page }) => {
  await open(page, {
    [`POST ${LIST}`]: [
      refusal(409, "conflict", "backup_running", "A backup is already waiting or running."),
      NOT_SET_UP,
    ],
  });
  await now(page).click();
  await expect(page.getByRole("alert")).toHaveText("A backup is already waiting or running.");
  await now(page).click();
  await expect(page.getByRole("alert")).toContainText("Backups are not set up on this install.");
  await expect(page.getByRole("alert").locator("code")).toHaveText("krishiv-host backup init");
});

pageTest("the restore command names the newest complete backup, and is copied, never run", async ({ page }) => {
  await page.addInitScript(() => {
    const copied: string[] = [];
    Object.assign(window, { copied });
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText: (t: string) => (copied.push(t), Promise.resolve()) },
    });
  });
  await open(page, {}, "?tab=restore");
  await expect(page.getByText("Everything written since the backup is lost.")).toBeVisible();
  await expect(page.getByText("Without the kit nobody can open a backup.")).toBeVisible();
  await expect(now(page)).toHaveCount(0);
  const command = `krishiv-host restore ${BACKUPS[1]!.id} --kit KIT_FILE`;
  await expect(page.getByText(command, { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Copy the command that tries a restore" }).click();
  await page.getByRole("button", { name: "Copy the command that restores" }).click();
  await expect
    .poll(() => page.evaluate(() => (window as unknown as { copied: string[] }).copied))
    .toEqual([`${command} --dry-run`, command]);
  await expect(page.getByRole("button", { name: /^Restore/ })).toHaveCount(0);
});
