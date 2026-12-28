// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import {
  backupsQuery,
  editOf,
  failureText,
  parseKeep,
  refusedField,
  restoreCommands,
  sameEdit,
  stateText,
  summaryText,
  targetText,
  tookMs,
  triggerText,
  whenText,
  type Backup,
  type BackupSchedule,
} from "./backups.ts";

const SCHEDULE: BackupSchedule = {
  enabled: true,
  cron: "0 2 * * *",
  timezone: "UTC",
  keep: 7,
  target: "install",
  targets: [{ name: "install", same_machine: true }],
  version: 3,
};

describe("a backup in words", () => {
  it("shows a name it does not know as it is", () => {
    expect(stateText("complete")).toBe("Complete");
    expect(stateText("paused")).toBe("paused");
    expect(stateText("constructor")).toBe("constructor");
    expect(triggerText("upgrade")).toBe("Before an upgrade");
    expect(triggerText("clone")).toBe("clone");
    expect(targetText("install")).toBe("This install's object store");
    expect(targetText("offsite")).toBe("offsite");
  });

  it("says why one failed", () => {
    expect(failureText({ reason: "disk_full" })).toBe("There is no room left where backups are kept.");
    expect(failureText({ reason: "moved" })).toBe("Reason: moved");
    expect(failureText({ reason: null })).toBeUndefined();
  });

  it("has a duration only when it ended after it started", () => {
    const started_at = "2026-11-28T02:00:00Z";
    expect(tookMs({ started_at, finished_at: "2026-11-28T02:01:12Z" })).toBe(72_000);
    expect(tookMs({ started_at, finished_at: null })).toBeUndefined();
    expect(tookMs({ started_at, finished_at: "2026-11-28T01:59:59Z" })).toBeUndefined();
  });

  it("gives times in the person's zone", () => {
    expect(whenText("2026-11-28T23:30:00Z", "en-GB", "Asia/Kolkata")).toBe("29 Nov 2026, 05:00");
    expect(whenText("soon", "en-GB", "UTC")).toBe("soon");
  });
});

describe("the list's reads", () => {
  const every = (...states: string[]) =>
    backupsQuery().refetchInterval({
      state: { data: { pages: [{ items: states.map((state) => ({ state }) as Backup) }] } },
    });
  it("are repeated only while a backup waits or runs", () => {
    expect(every("complete", "queued")).toBe(5000);
    expect(every("running")).toBe(5000);
    expect(every("complete", "failed")).toBe(false);
    expect(backupsQuery().refetchInterval({ state: {} })).toBe(false);
  });
});

describe("the schedule's form", () => {
  it("takes 1 to 90 backups to keep", () => {
    expect(["1", " 90 ", "0", "91", "", "7.5", "many"].map(parseKeep)).toEqual([
      1,
      90,
      undefined,
      undefined,
      undefined,
      undefined,
      undefined,
    ]);
  });

  it("sees a change, and not spaces around a value", () => {
    const edit = editOf(SCHEDULE);
    expect(sameEdit(edit, { ...edit, cron: " 0 2 * * * ", keep: "7 " })).toBe(true);
    for (const change of [{ enabled: false }, { cron: "0 3 * * *" }, { timezone: "Asia/Kolkata" }, { keep: "8" }])
      expect(sameEdit(edit, { ...edit, ...change })).toBe(false);
    expect(sameEdit(edit, { ...edit, target: "offsite" })).toBe(false);
  });

  it("puts a schedule in one line", () => {
    expect(summaryText(SCHEDULE)).toBe("“0 2 * * *” in UTC, 7 kept, at This install's object store");
    expect(summaryText({ ...SCHEDULE, enabled: false })).toMatch(/^off, /);
  });

  it("finds the field a refusal is about", () => {
    const refusal = (cls: string, hint?: string) =>
      new ApiError(422, { code: "unprocessable", class: cls, message: "no", hint, support_id: "s" });
    expect(refusedField(refusal("invalid_schedule", "Change `timezone`."))).toBe("timezone");
    expect(refusedField(refusal("invalid_schedule"))).toBe("cron");
    expect(refusedField(refusal("backup_target_unknown", "Add it to `[backup.targets]`."))).toBe("target");
    expect(refusedField(refusal("backup_not_set_up"))).toBeUndefined();
  });
});

describe("the restore commands", () => {
  it("name the backup, or say where its id goes", () => {
    expect(restoreCommands("bkp_1")).toEqual({
      attempt: "bin/krishiv-host restore bkp_1 --kit KIT_FILE --dry-run",
      run: "bin/krishiv-host restore bkp_1 --kit KIT_FILE",
    });
    expect(restoreCommands(undefined).run).toContain("BACKUP_ID");
  });
});
