// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { atTime, expressionOf, pickOf, repeatAs, timeOf } from "./cron";

describe("the schedule picker", () => {
  it.each([
    ["15 * * * *", "hourly"],
    ["0 2 * * *", "daily"],
    ["30 6 * * 1-5", "weekdays"],
    ["0 9 * * 0", "weekly"],
    ["5 23 31 * *", "monthly"],
  ])("reads %s as %s and writes the same text", (text, repeat) => {
    const pick = pickOf(text);
    expect(pick.repeat).toBe(repeat);
    expect(expressionOf(pick)).toBe(text);
  });

  it("reads the server's names and both Sundays", () => {
    expect(pickOf("0 2 * * MON-FRI").repeat).toBe("weekdays");
    expect(pickOf("0 2 * * Tue")).toMatchObject({ repeat: "weekly", weekday: 2 });
    expect(pickOf("0 2 * * 7")).toMatchObject({ repeat: "weekly", weekday: 0 });
    expect(pickOf("  05  02 * * * ")).toMatchObject({ repeat: "daily", hour: 2, minute: 5 });
  });

  it.each([
    "*/5 * * * *",
    "0 2,14 * * *",
    "0 2 1 * 1",
    "0 2 * 6 *",
    "0 * * * 1",
    "0 * 1 * *",
    "0 0 2 * * *",
    "0 2 * * 1,3",
    "0 2 * * 8",
    "0 2 32 * *",
    "0 2 0 * *",
    "0 24 * * *",
    "60 2 * * *",
    "0 2 * *",
    "@daily",
    "",
    " 0 2  * * 1-6",
  ])("keeps %j as cron, unchanged", (text) => {
    const pick = pickOf(text);
    expect(pick.repeat).toBe("cron");
    expect(expressionOf(pick)).toBe(text);
  });

  it("keeps the time across choices and hands the text to cron", () => {
    const daily = pickOf("45 7 * * *");
    expect(expressionOf(repeatAs(daily, "weekly"))).toBe("45 7 * * 1");
    expect(expressionOf(repeatAs(daily, "hourly"))).toBe("45 * * * *");
    expect(expressionOf(repeatAs(repeatAs(daily, "weekdays"), "cron"))).toBe("45 7 * * 1-5");
    expect(expressionOf(repeatAs(pickOf("*/5 * * * *"), "daily"))).toBe("0 2 * * *");
  });

  it("reads and writes the time input", () => {
    const pick = pickOf("5 7 * * *");
    expect(timeOf(pick)).toBe("07:05");
    expect(expressionOf(atTime(pick, "23:40"))).toBe("40 23 * * *");
    expect(atTime(pick, "")).toBe(pick);
    expect(atTime(pick, "24:00")).toBe(pick);
  });
});
