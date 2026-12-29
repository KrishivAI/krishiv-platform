// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { DEFAULT_LIFE, endAllowed, isLive, reasonText, titleTooLong } from "./results.ts";

const NOW = Date.parse("2026-12-27T12:00:00Z");
const HOUR = 3_600_000;

describe("endAllowed", () => {
  it("takes one hour to 30 days", () => {
    expect(endAllowed(NOW + DEFAULT_LIFE, NOW)).toBe(true);
    expect(endAllowed(NOW + HOUR, NOW)).toBe(true);
    expect(endAllowed(NOW + 720 * HOUR, NOW)).toBe(true);
  });
  it("refuses a time that is too near, too far or not a time", () => {
    expect(endAllowed(NOW + HOUR / 2, NOW)).toBe(false);
    expect(endAllowed(NOW + 720 * HOUR + 1, NOW)).toBe(false);
    expect(endAllowed(undefined, NOW)).toBe(false);
  });
});

describe("titleTooLong", () => {
  it("counts characters, not UTF-16 units", () => {
    expect(titleTooLong("😀".repeat(200))).toBe(false);
    expect(titleTooLong("a".repeat(201))).toBe(true);
  });
});

describe("reasonText", () => {
  it("has words for the server's reasons", () => {
    expect(reasonText({ state: "failed", end_reason: "timed_out" })).toContain("took too long");
    expect(reasonText({ state: "ended", end_reason: "switched_off" })).toContain("switched off");
  });
  it("names an error class it does not know", () => {
    expect(reasonText({ state: "failed", end_reason: "DIVIDE_BY_ZERO" })).toBe("Reason: DIVIDE_BY_ZERO");
  });
  it("does not read a reason from the object's own properties", () => {
    expect(reasonText({ state: "failed", end_reason: "constructor" })).toBe("");
  });
  it("says who can end a share when a person did", () => {
    expect(reasonText({ state: "ended", end_reason: "ended" })).toContain("ended by");
  });
});

describe("isLive", () => {
  it("is a share that is copied or can be read", () => {
    expect((["copying", "ready", "failed", "ended"] as const).filter((state) => isLive({ state }))).toEqual([
      "copying",
      "ready",
    ]);
  });
});
