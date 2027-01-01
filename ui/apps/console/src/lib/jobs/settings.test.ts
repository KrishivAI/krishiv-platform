// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, test } from "vitest";
import { unscheduledText, type Trigger } from "./model.ts";
import { overlapText, retryText, startsText } from "./settings.ts";

const FILE = { kind: "file_arrived", path: "/Volumes/main/sales/in" } as unknown as Trigger;
const OTHER = { kind: "job_finished", job: "job_x" } as unknown as Trigger;

test("a job without a schedule says what starts it", () => {
  expect(unscheduledText([])).toBe("No schedule: the job runs when someone starts it.");
  expect(unscheduledText([FILE])).toBe("No schedule: the job runs when a file arrives.");
  expect(unscheduledText([OTHER, OTHER])).toBe("No schedule: the job runs when another job ends.");
  expect(unscheduledText([FILE, OTHER])).toBe("No schedule: the job runs when a file arrives or another job ends.");
});

const cron = (overlap?: string) =>
  ({ kind: "cron", expression: "0 6 * * *", time_zone: "UTC", ...(overlap ? { overlap } : {}) }) as Trigger;

test("when a job starts", () => {
  expect(startsText([], "en")).toEqual(["When someone starts it"]);
  expect(startsText([FILE, OTHER], "en")).toEqual([
    "When a file arrives in /Volumes/main/sales/in",
    "When job_x ends: Succeeded",
  ]);
  const csv = { ...FILE, glob: "*.csv" } as Trigger;
  const either = { ...OTHER, states: ["failed", "timed_out"] } as unknown as Trigger;
  expect(startsText([csv, either], "en")).toEqual([
    "When a file arrives in /Volumes/main/sales/in, matching *.csv",
    "When job_x ends: Failed or Timed out",
  ]);
  const every = (seconds: number) => ({ ...FILE, min_interval_seconds: seconds }) as unknown as Trigger;
  expect(startsText([60, 90, 3600, 3601].map(every), "en")).toEqual(
    ["1 minute", "1 minute 30 seconds", "1 hour", "3,601 seconds"].map(
      (time) => `When a file arrives in /Volumes/main/sales/in, at most once every ${time}`,
    ),
  );
  expect(startsText([cron()], "en")).toEqual(["Every day, 06:00 UTC"]);
});

test("what happens to a run that is still going", () => {
  expect(overlapText([cron("skip")])).toBe("Skip the new one");
  expect(overlapText([cron("replace")])).toBe("Stop it and start the new one");
  expect(overlapText([cron("a newer word")])).toBeUndefined();
  expect(overlapText([])).toBeUndefined();
  expect(overlapText([cron()])).toBe("Skip the new one");
  expect(overlapText([cron(), cron("skip")])).toBe("Skip the new one");
  expect(overlapText([cron("skip"), cron("replace")])).toBe("Set for each schedule");
});

test("how often a failed step is tried again", () => {
  expect(retryText([{}, { retries: 0 }])).toBe("Do not try again");
  expect(retryText([{ retries: 1 }])).toBe("Try once more");
  expect(retryText([{ retries: 3 }, { retries: 3 }])).toBe("Try 3 more times");
  expect(retryText([{ retries: 1 }, {}])).toBe("Set for each step");
  // The items of a loop are what is tried again.
  expect(retryText([{ retries: 0, task: { kind: "sql", retries: 3 } }])).toBe("Try 3 more times");
  expect(retryText([{ retries: 0 }, { retries: 0, task: { kind: "sql", retries: 3 } }])).toBe("Set for each step");
  expect(retryText([{ retries: 0, task: { kind: "sql" } }])).toBe("Do not try again");
  // A condition is never tried again.
  expect(
    retryText([
      { kind: "sql", retries: 3 },
      { kind: "condition", retries: 0 },
    ]),
  ).toBe("Try 3 more times");
});
