// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { parseView, rangeOf, rangeText, rowsOf, timeText, viewSearch, type UsageGroup } from "./model.ts";

const NOW = Date.parse("2026-01-15T10:30:00Z");
const group = (over: Partial<UsageGroup>): UsageGroup => ({
  queries: 1,
  wall_ns: 0,
  cpu_ns: 0,
  bytes_scanned: 0,
  ...over,
});

describe("the view in the address", () => {
  it("leaves the defaults out and reads back what it wrote", () => {
    expect(viewSearch({ period: "30d", by: "person" })).toBe("");
    const view = { period: "last", by: "compute" } as const;
    expect(viewSearch(view)).toBe("?period=last&by=compute");
    expect(parseView(new URLSearchParams(viewSearch(view)))).toEqual(view);
  });
  it("takes the default for a value it does not know", () => {
    expect(parseView(new URLSearchParams("period=year&by=team"))).toEqual({ period: "30d", by: "person" });
  });
});

describe("a period's range", () => {
  it("counts days back from now", () => {
    expect(rangeOf("7d", NOW)).toEqual({ from: "2026-01-08T10:30:00.000Z", to: "2026-01-15T10:30:00.000Z" });
    expect(rangeOf("30d", NOW).from).toBe("2025-12-16T10:30:00.000Z");
  });
  it("takes whole UTC months, over a year's end too", () => {
    expect(rangeOf("month", NOW)).toEqual({ from: "2026-01-01T00:00:00.000Z", to: "2026-01-15T10:30:00.000Z" });
    expect(rangeOf("last", NOW)).toEqual({ from: "2025-12-01T00:00:00.000Z", to: "2026-01-01T00:00:00.000Z" });
  });
  it("is never empty at a month's first moment", () => {
    const r = rangeOf("month", Date.parse("2026-02-01T00:00:00Z"));
    expect(Date.parse(r.to)).toBeGreaterThan(Date.parse(r.from));
  });
  it("names the last day inside it, not the exclusive end", () => {
    expect(rangeText("2025-12-01T00:00:00Z", "2026-01-01T00:00:00Z", "en")).toBe("Dec 1, 2025 to Dec 31, 2025, UTC");
  });
});

describe("times", () => {
  it("turns to hours from an hour on", () => {
    expect(timeText(1.4e9, "en")).toBe("1.4 s");
    expect(timeText(3_599e9, "en")).toBe("1 h 0 min");
    expect(timeText(11_100e9, "en")).toBe("3 h 5 min");
  });
});

describe("the rows", () => {
  it("come by queries, most first, and say so when a query had no such key", () => {
    const rows = rowsOf(
      [group({ queries: 2, job: "job_1" }), group({ queries: 9, job: null }), group({ queries: 5, job: "job_2" })],
      "job",
    );
    expect(rows.map((r) => [r.name, r.known])).toEqual([
      ["Not from a job", false],
      ["job_2", true],
      ["job_1", true],
    ]);
  });
  it("show a person's name, the id without one, and what is not a person", () => {
    const rows = rowsOf(
      [
        group({ queries: 3, person: "usr_a", person_name: "Asha Rao", person_kind: "person" }),
        group({ queries: 2, person: "sp_n", person_name: "nightly", person_kind: "service" }),
        group({ queries: 1, person: "usr_gone", person_name: null }),
      ],
      "person",
    );
    expect(rows.map((r) => [r.name, r.note])).toEqual([
      ["Asha Rao", ""],
      ["nightly", "Service principal"],
      ["usr_gone", ""],
    ]);
  });
  it("put days newest first", () => {
    const rows = rowsOf([group({ queries: 9, day: "2026-01-01" }), group({ day: "2026-01-02" })], "day", "en");
    expect(rows.map((r) => r.name)).toEqual(["Jan 2, 2026", "Jan 1, 2026"]);
  });
});
