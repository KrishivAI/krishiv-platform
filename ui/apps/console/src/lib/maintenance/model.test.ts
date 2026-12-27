// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { type Maintenance, ownTexts, parseNumber, turnsOrphansOn, updateOf } from "./model.ts";

const settings = (): Maintenance => ({
  version: 3,
  can_change: true,
  applies: true,
  snapshot_expiry: {
    enabled: { value: false, source: "table", inherited: true },
    keep_days: { value: 30, source: "workspace", inherited: 30, floor: 1, ceiling: 3650 },
    keep_last: { value: 5, source: "table", inherited: 1, floor: 1, ceiling: 10_000 },
  },
  orphans: {
    enabled: { value: false, source: "default", inherited: false },
    older_than_days: { value: 7, source: "default", inherited: 7, floor: 7, ceiling: 3650 },
  },
});

describe("ownTexts", () => {
  it("shows only what the level sets itself", () => {
    const none = { expiry: "", keepDays: "", keepLast: "", orphans: "", olderThan: "" };
    expect(ownTexts(settings(), "table")).toEqual({ ...none, expiry: "off", keepLast: "5" });
    expect(ownTexts(settings(), "workspace")).toEqual({ ...none, keepDays: "30" });
  });
});

describe("parseNumber", () => {
  it.each([
    ["", null],
    ["  ", null],
    ["7", 7],
    [" 3650 ", 3650],
    ["6", undefined],
    ["3651", undefined],
    ["7.5", undefined],
    ["-8", undefined],
    ["1e2", undefined],
    ["ten", undefined],
  ])("%j is %j", (text, value) => {
    expect(parseNumber(settings(), "olderThan", text)).toBe(value);
  });
});

describe("updateOf", () => {
  it("sends every setting of the level, null where it inherits", () => {
    const s = settings();
    expect(updateOf(s, { ...ownTexts(s, "table"), keepLast: "", orphans: "on", olderThan: "14" })).toEqual({
      snapshot_expiry: { enabled: false, keep_days: null, keep_last: null },
      orphans: { enabled: true, older_than_days: 14 },
    });
  });
});

describe("turnsOrphansOn", () => {
  it.each([
    { value: false, inherited: false, text: "on", asks: true },
    { value: false, inherited: true, text: "", asks: true },
    { value: false, inherited: false, text: "", asks: false },
    { value: false, inherited: true, text: "off", asks: false },
    { value: true, inherited: false, text: "on", asks: false },
  ])("now $value, inherited $inherited, chosen '$text': $asks", ({ value, inherited, text, asks }) => {
    const s = settings();
    s.orphans.enabled = { value, inherited, source: "table" };
    expect(turnsOrphansOn(s, { ...ownTexts(s, "table"), orphans: text })).toBe(asks);
  });
});
