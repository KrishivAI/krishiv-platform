// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { madeText, scheduleText } from "./backup-words.ts";
import { standingOf, type Backup } from "./backups.ts";

const now = Date.parse("2026-11-28T17:41:00Z");
const reader = { now, locale: "en-GB", timeZone: "UTC" };

it("a backup's moment is said by the calendar day of the person's zone", () => {
  expect(madeText("2026-11-28T02:00:00Z", reader)).toBe("Today at 02:00");
  expect(madeText("2026-11-27T02:00:00Z", reader)).toBe("Yesterday at 02:00");
  expect(madeText("2026-11-20T02:00:00Z", reader)).toBe("20 November at 02:00");
  expect(madeText("2026-11-28T02:00:00Z", { ...reader, timeZone: "America/Los_Angeles" })).toBe("Yesterday at 18:00");
});

describe("the schedule", () => {
  const said = (cron: string, timezone = "UTC", enabled = true) => scheduleText({ cron, timezone, enabled }, reader);
  it("is said in words, and what only cron says as it is", () => {
    expect(said("0 2 * * *")).toBe("Every day at 02:00");
    expect(said("15 * * * *")).toBe("Every hour at minute 15");
    expect(said("0 2 * * 1-5")).toBe("Every weekday at 02:00");
    expect(said("0 2 * * 0")).toBe("Every Sunday at 02:00");
    expect(said("0 2 1 * *")).toBe("Every month on day 1 at 02:00");
    expect(said("0 2 1,15 * *")).toBe("0 2 1,15 * *");
  });
  it("names its zone when it is not the person's, and says when it is off", () => {
    expect(said("0 2 * * *", "Asia/Kolkata")).toBe("Every day at 02:00 (Asia/Kolkata)");
    expect(said("0 2 * * *", "UTC", false)).toBe("Off");
  });
});

it("the backups stand by what came after the last complete one", () => {
  const b = (id: string, state: string, verified_at?: string) => ({ id, state, verified_at }) as unknown as Backup;
  expect(standingOf([])).toEqual({ failures: 0 });
  const all = [
    b("5", "running"),
    b("4", "failed"),
    b("3", "failed"),
    b("2", "complete"),
    b("1", "complete", "2026-11-26"),
  ];
  const at = standingOf([...all, b("0", "failed")]);
  expect([at.open?.id, at.failed?.id, at.last?.id, at.failures, at.tried]).toEqual(["5", "4", "2", 2, "2026-11-26"]);
  // An older failure says nothing once a backup was made.
  expect(standingOf(all.slice(3)).failed).toBeUndefined();
  expect(standingOf([b("1", "failed")])).toMatchObject({ failures: 1, failed: { id: "1" } });
});
