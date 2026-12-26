// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, it } from "vitest";
import { repeatText } from "./schedule-text";

it.each([
  ["15 * * * *", "Every hour, minute 15"],
  ["0 2 * * *", "Every day, 02:00"],
  ["30 6 * * 1-5", "Monday to Friday, 06:30"],
  ["0 9 * * 0", "Every week, Sunday, 09:00"],
  ["5 23 31 * *", "Every month, day 31, 23:05"],
  ["*/5 * * * *", "*/5 * * * *"],
  ["", "Cron"],
])("says %s as %s", (expression, text) => {
  expect(repeatText(expression, "en")).toBe(text);
});
