// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { changeText, clockText, cut, fullText, notAllowed, rangeText, tickText, timeTick, valueText } from "./text.ts";
import { DAY } from "./scale.ts";

describe("text", () => {
  it("writes numbers for their place", () => {
    expect([1234.5, 12.345, 0, 0.01234, 12_345_678].map((n) => valueText(n, "en"))).toEqual([
      "1,235",
      "12.35",
      "0",
      "0.0123",
      "12.35M",
    ]);
    expect([tickText(5000, "en"), tickText(20_000, "en")]).toEqual(["5,000", "20K"]);
    expect([fullText(1234.5, "en"), fullText(0.00000001, "en"), fullText(0, "en")]).toEqual(["1,234.5", "1E-8", "0"]);
  });

  it("says the direction of a change in words", () => {
    expect(changeText(110, 100, "en")).toMatch(/up.*10%/i);
    expect(changeText(90, 100, "en")).toMatch(/down.*10%/i);
  });

  it("writes a time without seconds, with its day when that is not today", () => {
    const now = new Date(2026, 11, 30, 18, 0).getTime();
    expect(clockText(new Date(2026, 11, 30, 17, 41, 9).getTime(), now, "en")).toBe("17:41");
    expect(clockText(new Date(2026, 11, 29, 0, 5).getTime(), now, "en")).toBe("Dec 29, 00:05");
  });

  it("names a range, and cuts a long label", () => {
    expect(rangeText("last_24h", "en")).toMatch(/24/);
    expect(cut("abcdefghij", 33)).toBe("abcd…");
    expect(cut("abc", 33)).toBe("abc");
  });

  it("writes a tick as the step asks", () => {
    const at = Date.UTC(2026, 10, 1);
    expect(timeTick(at, [at, at + DAY], "en")).toMatch(/Nov/);
    expect(timeTick(at + DAY / 2, [at, at + DAY / 2], "en")).toMatch(/12:00/);
  });

  it("knows the engine's permission errors", () => {
    expect(notAllowed("INSUFFICIENT_TABLE_PRIVILEGE")).toBe(true);
    expect(notAllowed("permission_denied")).toBe(true);
    expect(notAllowed("TABLE_OR_VIEW_NOT_FOUND")).toBe(false);
  });
});
