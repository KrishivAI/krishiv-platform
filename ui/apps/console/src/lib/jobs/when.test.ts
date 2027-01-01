// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, it } from "vitest";
import { setTimeZone } from "#lib/i18n/runtime.svelte.ts";
import { atText, daysFrom, nameText, nextText, shortText, dateText, longText } from "./when.ts";

const now = new Date(2026, 11, 30, 9, 0).getTime(); // a Wednesday, by the reader's clock
const at = (day: number, hour = 6) => new Date(2026, 11, day, hour, 0).toISOString();

describe("a day and a clock in words", () => {
  it("names the days beside today", () => {
    expect(atText(at(30), now, "en")).toBe("today at 06:00");
    expect(atText(at(31), now, "en")).toBe("tomorrow at 06:00");
    expect(atText(at(29), now, "en")).toBe("yesterday at 06:00");
    expect(nameText(at(30), now, "en")).toBe("Today, 06:00");
    expect(nameText(at(29), now, "en")).toBe("Yesterday, 06:00");
  });
  it("names the weekday within a week, and the date from there on", () => {
    expect(atText(at(28), now, "en")).toBe("Monday at 06:00");
    expect(nameText(at(28), now, "en")).toBe("Monday, 06:00");
    expect(shortText(at(31), now, "en")).toBe("Thu 06:00");
    expect(shortText(at(23), now, "en")).toBe("Dec 23 06:00");
    expect(shortText(at(38), now, "en")).toBe("Jan 7, 2027 06:00");
  });
  it("has the seconds only beside another time in the same minute", () => {
    const [first, second] = [at(30), new Date(2026, 11, 30, 6, 0, 30).toISOString()];
    expect(nameText(first, now, "en", [second, first, at(29)])).toBe("Today, 06:00:00");
    expect(nameText(second, now, "en", [second, first, at(29)])).toBe("Today, 06:00:30");
    expect(nameText(at(29), now, "en", [second, first, at(29)])).toBe("Yesterday, 06:00");
  });
  it("writes midnight as 00:00", () => expect(atText(at(30, 0), now, "en")).toBe("today at 00:00"));
  it("counts calendar days, not hours", () => {
    expect(daysFrom(now, Date.parse(at(31, 0)))).toBe(1);
    expect(daysFrom(now, Date.parse(at(29, 23)))).toBe(-1);
  });
  it("says nothing for a time that cannot be read", () => {
    expect(atText(undefined, now, "en")).toBe("");
    expect(nameText("soon", now, "en")).toBe("");
    expect(shortText("soon", now, "en")).toBe("");
  });
});

describe("the next run of a schedule", () => {
  afterEach(() => setTimeZone(undefined));
  const noon = Date.parse("2026-12-31T12:00:00Z");
  const next = (iso: string, zone?: string) => nextText(iso, zone, noon, "en");
  it("is by the schedule's clock, with its zone, where the reader's says something else", () => {
    setTimeZone("UTC");
    expect(next("2027-01-01T05:00:00Z", "Europe/Berlin")).toBe("tomorrow at 06:00 Europe/Berlin");
    expect(next("2026-12-31T20:00:00Z", "Asia/Kolkata")).toBe("tomorrow at 01:30 Asia/Kolkata");
  });
  it("is by the reader's clock alone where both say the same", () => {
    setTimeZone("Europe/Paris");
    expect(next("2027-01-01T05:00:00Z", "Europe/Berlin")).toBe("tomorrow at 06:00");
  });
  it("names the zone where the clock is the same and the day is not", () => {
    setTimeZone("Pacific/Pago_Pago"); // 24 hours behind Tongatapu
    expect(next("2027-01-01T05:00:00Z", "Pacific/Tongatapu")).toBe("today at 18:00 Pacific/Tongatapu");
  });
  it("is by the reader's clock when the schedule has no zone, or one that is not known here", () => {
    setTimeZone("UTC");
    expect(next("2027-01-01T05:00:00Z")).toBe("tomorrow at 05:00");
    expect(next("2027-01-01T05:00:00Z", "Mars/Olympus")).toBe("tomorrow at 05:00");
    expect(next("soon", "Europe/Berlin")).toBe("");
  });
});

describe("in the profile's zone, whatever the browser's is", () => {
  afterEach(() => setTimeZone(undefined));
  const noon = Date.parse("2026-12-31T12:00:00Z");
  it("the clock, the day beside today and the year", () => {
    const late = "2026-12-31T20:00:00Z";
    setTimeZone("UTC");
    expect(atText(late, noon, "en")).toBe("today at 20:00");
    setTimeZone("Asia/Kolkata");
    expect(atText(late, noon, "en")).toBe("tomorrow at 01:30");
    expect(shortText("2027-01-10T20:00:00Z", noon, "en")).toBe("Jan 11, 2027 01:30");
    expect(dateText(Date.parse("2026-12-10T20:00:00Z"), noon, "en-GB")).toBe("11 Dec");
    setTimeZone("America/New_York");
    expect(nameText("2026-12-31T03:00:00Z", noon, "en")).toBe("Yesterday, 22:00");
  });
  it("a day of 23 hours is one day", () => {
    setTimeZone("Europe/Berlin");
    expect(daysFrom(Date.parse("2026-03-28T12:00:00Z"), Date.parse("2026-03-29T22:30:00Z"))).toBe(2);
    expect(daysFrom(Date.parse("2026-03-28T23:30:00Z"), Date.parse("2026-03-29T21:30:00Z"))).toBe(0);
  });
});

it("how long a run took is said in whole words", () => {
  expect(longText(400, "en")).toBe("0.4 seconds");
  expect(longText(1_000, "en")).toBe("1 second");
  expect(longText(46_200, "en")).toBe("46 seconds");
  expect(longText(59_800, "en")).toBe("1 minute");
  expect(longText(125_000, "en")).toBe("2 minutes 5 seconds");
  expect(longText(3_780_000, "en")).toBe("1 hour 3 minutes");
});

it("the days under a chart", () => {
  const now = new Date(2026, 11, 30, 9).getTime();
  expect(dateText(new Date(2026, 11, 30, 6).getTime(), now, "en-GB")).toBe("today");
  expect(dateText(new Date(2026, 11, 11, 6).getTime(), now, "en-GB")).toBe("11 Dec");
});
