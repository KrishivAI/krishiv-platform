// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, test } from "vitest";
import { limitText, parseLimit } from "./quotas";

test("an empty field is no limit, and no limit is an empty field", () => {
  expect(parseLimit("  ")).toBeNull();
  expect(limitText(null)).toBe("");
  expect(limitText(undefined)).toBe("");
});

test("a limit of 0 is a limit", () => {
  expect(parseLimit("0")).toBe(0);
  expect(limitText(0)).toBe("0");
});

test("whole numbers are read, with spaces around them", () => {
  expect(parseLimit(" 64 ")).toBe(64);
  expect(parseLimit("9007199254740991")).toBe(Number.MAX_SAFE_INTEGER);
});

test.each(["-1", "1.5", "1e3", "0x10", "1,000", "many", "9007199254740992"])("%s is not a limit", (text) => {
  expect(parseLimit(text)).toBeUndefined();
});
