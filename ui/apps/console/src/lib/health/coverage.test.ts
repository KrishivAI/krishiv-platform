// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { causeName, cutAfterDays, explainedPercent, noFailures, weekCauses, weekText } from "./coverage";

describe("the share a rule explained", () => {
  it("is of the diagnosed failures, and nothing when none is diagnosed", () => {
    expect(explainedPercent({ explained: 3, unexplained: 1 })).toBe(75);
    expect(explainedPercent({ explained: 0, unexplained: 0 })).toBeUndefined();
  });
  it("is 0 or 100 only when it is none or all of them", () => {
    expect(explainedPercent({ explained: 0, unexplained: 4 })).toBe(0);
    expect(explainedPercent({ explained: 4, unexplained: 0 })).toBe(100);
    expect(explainedPercent({ explained: 1, unexplained: 999 })).toBe(1);
    expect(explainedPercent({ explained: 999, unexplained: 1 })).toBe(99);
  });
});

describe("a week", () => {
  it("is named by its first and last day in UTC, whatever the time zone", () => {
    const text = weekText({ starts_at: "2026-11-23T00:00:00Z", ends_at: "2026-11-30T00:00:00Z" }, "en-US");
    expect(text.replace(/\s/gu, " ")).toBe("Nov 23 – 29, 2026");
  });
  it("that cannot be read keeps the server's own text", () => {
    expect(weekText({ starts_at: "soon", ends_at: "later" }, "en-US")).toBe("soon");
  });
  it("names its three most frequent causes and counts the others", () => {
    const causes = [5, 4, 3, 2, 1].map((count) => ({ cause: `c${count}`, count }));
    expect(weekCauses({ causes })).toEqual({ shown: causes.slice(0, 3), others: 3 });
    expect(weekCauses({ causes: [] })).toEqual({ shown: [], others: 0 });
  });
});

describe("the answer", () => {
  it("says for how long history is kept only when that cut the weeks shown", () => {
    const weeks = (partly: boolean, n = 4) =>
      Array.from({ length: n }, (_, i) => ({ partly_kept: partly && i === n - 1 })) as Parameters<
        typeof cutAfterDays
      >[0]["weeks"];
    expect(cutAfterDays({ kept_days: 21, weeks: weeks(true) })).toBe(21);
    expect(cutAfterDays({ kept_days: 7, weeks: weeks(false, 2) })).toBe(7);
    expect(cutAfterDays({ kept_days: 30, weeks: weeks(false) })).toBeUndefined();
    expect(cutAfterDays({ weeks: weeks(false) })).toBeUndefined();
  });
  it("has no failures only when no week has one", () => {
    const week = (failures: number) => ({ failures }) as Parameters<typeof noFailures>[0]["weeks"][number];
    expect(noFailures({ weeks: [week(0), week(0)] })).toBe(true);
    expect(noFailures({ weeks: [week(0), week(2)] })).toBe(false);
  });
});

it("a cause this console does not know keeps its own word, also one every object has", () => {
  expect(causeName("query_error")).toBe("Error in the query");
  expect(causeName("solar_flare")).toBe("solar_flare");
  expect(causeName("constructor")).toBe("constructor");
});
