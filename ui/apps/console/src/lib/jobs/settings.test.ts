// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, test } from "vitest";
import type { Trigger } from "./model.ts";
import { overlapText, retryText, startsText } from "./settings.ts";

const cron = (overlap?: string) =>
  ({ kind: "cron", expression: "0 6 * * *", time_zone: "UTC", ...(overlap ? { overlap } : {}) }) as Trigger;

test("when a job starts", () => {
  expect(startsText([], "en")).toEqual(["When someone starts it"]);
  expect(startsText([cron()], "en")).toEqual(["Every day, 06:00 UTC"]);
});

test("what happens to a run that is still going", () => {
  expect(overlapText([cron("skip")])).toBe("Skip the new one");
  expect(overlapText([cron("replace")])).toBe("Stop it and start the new one");
  expect(overlapText([cron("a newer word")])).toBeUndefined();
  expect(overlapText([])).toBeUndefined();
});

test("how often a failed step is tried again", () => {
  expect(retryText([{}, { retries: 0 }])).toBe("Do not try again");
  expect(retryText([{ retries: 1 }])).toBe("Try once more");
  expect(retryText([{ retries: 3 }, { retries: 3 }])).toBe("Try 3 more times");
  expect(retryText([{ retries: 1 }, {}])).toBe("Set for each step");
});
