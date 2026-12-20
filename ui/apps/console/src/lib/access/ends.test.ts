// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, it } from "vitest";
import { setTimeZone } from "#lib/i18n/runtime.svelte.ts";
import { ended, endText, fromLocal, toLocal, zoneName } from "./ends.ts";

const iso = (text: string, zone: string) => {
  const at = fromLocal(text, zone);
  return at === undefined ? undefined : new Date(at).toISOString();
};

describe("an end in the person's time zone", () => {
  afterEach(() => setTimeZone(undefined));

  it("reads a field's value in the zone, and writes it back the same", () => {
    expect(iso("2026-12-01T09:30", "UTC")).toBe("2026-12-01T09:30:00.000Z");
    expect(iso("2026-12-01T09:30", "Asia/Kolkata")).toBe("2026-12-01T04:00:00.000Z");
    expect(iso("2026-07-01T00:00", "America/New_York")).toBe("2026-07-01T04:00:00.000Z");
    expect(toLocal(Date.parse("2026-12-01T04:00:59Z"), "Asia/Kolkata")).toBe("2026-12-01T09:30");
    expect(toLocal(Date.parse("2026-12-01T00:00:00Z"), "UTC")).toBe("2026-12-01T00:00");
  });

  it("takes the first of a time that happens twice, and moves a skipped one on", () => {
    // Berlin: 2026-10-25 03:00 back to 02:00; 2026-03-29 02:00 on to 03:00.
    expect(iso("2026-10-25T02:30", "Europe/Berlin")).toBe("2026-10-25T00:30:00.000Z");
    expect(iso("2026-10-25T03:30", "Europe/Berlin")).toBe("2026-10-25T02:30:00.000Z");
    expect(iso("2026-10-25T01:30", "Europe/Berlin")).toBe("2026-10-24T23:30:00.000Z");
    expect(iso("2026-03-29T02:30", "Europe/Berlin")).toBe("2026-03-29T01:30:00.000Z");
  });

  it("refuses what is no date and time", () => {
    for (const text of ["", "2026-12-01", "tomorrow", "2026-13-01T00:00"])
      expect(fromLocal(text, "UTC")).toBeUndefined();
  });

  it("shows an end in the zone set, and knows when it has passed", () => {
    setTimeZone("Asia/Kolkata");
    expect(zoneName()).toBe("Asia/Kolkata");
    expect(endText("2026-12-01T04:00:00Z").replace(/\s/g, " ")).toMatch(/Dec 1, 2026, 9:30 AM|1 Dec 2026, 09:30/);
    const at = Date.parse("2026-12-01T04:00:00Z");
    expect([ended("2026-12-01T04:00:00Z", at - 1), ended("2026-12-01T04:00:00Z", at), ended(undefined, at)]).toEqual([
      false,
      true,
      false,
    ]);
  });
});
