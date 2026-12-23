// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { analyticsWord, parseAnalytics, sameAnalytics } from "./analytics.ts";

describe("product analytics settings", () => {
  it("keeps events 7 to 395 whole days, and nothing else", () => {
    expect(parseAnalytics("days", "7")).toEqual({ ok: true, value: 7 });
    expect(parseAnalytics("days", " 395 ")).toEqual({ ok: true, value: 395 });
    for (const t of ["", "6", "396", "7.5", "-90", "1e2", "ninety"])
      expect(parseAnalytics("days", t), t).toEqual({ ok: false, problem: "Enter a whole number from 7 to 395." });
  });
  it("compares what is typed with what is served as values", () => {
    expect(sameAnalytics("days", " 030 ", 30)).toBe(true);
    expect(sameAnalytics("days", "31", 30)).toBe(false);
    expect(sameAnalytics("days", "", 30)).toBe(false);
    expect(sameAnalytics("events", "on", "on")).toBe(true);
    expect(sameAnalytics("events", "on", "off")).toBe(false);
  });
  it("sends the switch as the server writes it, and says it in words", () => {
    expect(parseAnalytics("events", "on")).toEqual({ ok: true, value: "on" });
    expect(analyticsWord("events", "on")).toBe("On");
    expect(analyticsWord("events", "off")).toBe("Off");
    expect(analyticsWord("days", "30")).toBe("30");
  });
});
