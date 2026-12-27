// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import {
  chartUnit,
  columnPath,
  daysOf,
  figureOf,
  hourColumns,
  measureOf,
  measuresOf,
  measureText,
  parseMeasure,
  parseView,
  rangeOf,
  rangeText,
  rowsOf,
  timeText,
  tooOld,
  viewSearch,
  type UsageBody,
  type UsageGroup,
} from "./model.ts";

const NOW = Date.parse("2026-01-15T10:30:00Z");
const group = (over: Partial<UsageGroup>): UsageGroup => ({
  kind: "value",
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
    expect(parseView(new URLSearchParams("period=year&by=city"))).toEqual({ period: "30d", by: "person" });
    expect(parseView(new URLSearchParams("by=tag:Cost-Center")).by).toBe("person");
  });
  it("keeps a cost tag's key", () => {
    const view = { period: "30d", by: "tag:cost_center" } as const;
    expect(parseView(new URLSearchParams(viewSearch(view)))).toEqual(view);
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

describe("a period whose hours are no longer kept", () => {
  it("has no teams and tags, and still has people", () => {
    // Last month began 45 days before this moment; the hours are kept for 35.
    expect(tooOld({ period: "last", by: "team" }, NOW)).toBe(true);
    expect(tooOld({ period: "last", by: "tag:cost_center" }, NOW)).toBe(true);
    expect(tooOld({ period: "last", by: "person" }, NOW)).toBe(false);
    expect(tooOld({ period: "30d", by: "team" }, NOW)).toBe(false);
  });
  it("still has them for last month in a month's first days", () => {
    expect(tooOld({ period: "last", by: "team" }, Date.parse("2026-01-03T00:00:00Z"))).toBe(false);
  });
});

describe("the columns from compute hours", () => {
  const answer = (totals: object, groups: UsageGroup[] = []) =>
    ({ totals: group(totals), groups, currency: "EUR" }) as unknown as UsageBody;
  it("are there only when the answer has a value, zero included", () => {
    expect(hourColumns(answer({ compute_hours: null }))).toEqual({ compute: false, core: false, cost: false });
    expect(hourColumns(answer({ compute_hours: 0, core_hours: 0 }))).toEqual({
      compute: true,
      core: true,
      cost: false,
    });
    expect(hourColumns(answer({}, [group({ cost: 12 })])).cost).toBe(true);
  });
  it("leaves cost out when the server names no currency", () => {
    expect(hourColumns({ totals: group({ cost: 12 }), groups: [] } as unknown as UsageBody).cost).toBe(false);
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
      [
        group({ queries: 2, job: "job_1" }),
        group({ kind: "none", queries: 9, job: null }),
        group({ queries: 5, job: "job_2" }),
      ],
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
  it("keep a tag value that reads like a special row apart from it, and in its place", () => {
    const rows = rowsOf(
      [
        group({ kind: "other", queries: 1, core_hours: 1 }),
        group({ queries: 2, core_hours: 5, tag: "kind:other" }),
        group({ queries: 3, core_hours: 3, tag: "nightly" }),
      ],
      "tag:env",
    );
    expect(rows.map((r) => r.name)).toEqual(["kind:other", "nightly", "Other values"]);
    expect(new Set(rows.map((r) => r.key)).size).toBe(3);
  });
  it("put days newest first", () => {
    const rows = rowsOf([group({ queries: 9, day: "2026-01-01" }), group({ day: "2026-01-02" })], "day", "en");
    expect(rows.map((r) => r.name)).toEqual(["Jan 2, 2026", "Jan 1, 2026"]);
  });
  it("come by core hours for a team, with free time and the like last", () => {
    const rows = rowsOf(
      [
        group({ kind: "idle", core_hours: 900 }),
        group({ kind: "not_attributed", core_hours: 1 }),
        group({ queries: 50, team: "team_a", team_name: "analytics", core_hours: 2 }),
        group({ queries: 1, team: "team_b", team_name: "data-eng", core_hours: 8 }),
        group({ kind: "none", team: null, core_hours: 4 }),
      ],
      "team",
    );
    expect(rows.map((r) => [r.name, r.known])).toEqual([
      ["data-eng", true],
      ["No team", false],
      ["analytics", true],
      ["Free compute time", false],
      ["Not attributed", false],
    ]);
  });
  it("keep a deleted team's id, and say when a tag has no value", () => {
    expect(rowsOf([group({ team: "team_gone", team_name: null })], "team")[0]).toMatchObject({
      note: "team_gone",
      known: true,
    });
    const tags = rowsOf([group({ kind: "none", tag: null }), group({ queries: 3, tag: "cc-7" })], "tag:cost_center");
    expect(tags.map((r) => r.name)).toEqual(["cc-7", "No value"]);
  });
});

describe("the measure", () => {
  const answer = (over: Partial<UsageBody>): UsageBody =>
    ({
      from: "2026-01-10T10:30:00Z",
      to: "2026-01-13T10:30:00Z",
      basis: "queries",
      totals: { queries: 3, wall_ns: 0, cpu_ns: 0, bytes_scanned: 0 },
      groups: [],
      ...over,
    }) as unknown as UsageBody;
  const metered = answer({
    basis: "hours",
    currency: "EUR",
    totals: { queries: 3, wall_ns: 0, cpu_ns: 0, bytes_scanned: 0, compute_hours: 2, core_hours: 8, cost: 40 },
  } as Partial<UsageBody>);

  it("stands in the address only when it was chosen", () => {
    expect(viewSearch({ period: "30d", by: "person" }, "read")).toBe("?measure=read");
    expect(parseMeasure("read")).toBe("read");
    expect(parseMeasure("rows")).toBeUndefined();
    expect(parseMeasure(null)).toBeUndefined();
  });

  it("offers only what the answer has, and falls back when the chosen one is missing", () => {
    expect(measuresOf(answer({}))).toEqual(["queries", "time", "cpu", "read"]);
    expect(measureOf("cost", answer({}))).toBe("queries");
    expect(measuresOf(metered)).toContain("cost");
    expect(measureOf(undefined, metered)).toBe("core");
    expect(measureOf("time", metered)).toBe("time");
  });

  it("tells a figure of 0 from one that is not known", () => {
    expect(figureOf(group({ core_hours: 0 }), "core")).toBe(0);
    expect(figureOf(group({}), "core")).toBeNull();
  });

  it("has every UTC day of the range: 0 when the answer leaves it out, not known when it has no figure", () => {
    const groups = [
      group({ day: "2026-01-11", queries: 7, core_hours: null }),
      group({ day: "2026-01-13", queries: 2, core_hours: 1.5 }),
      group({ kind: "idle", queries: 0, core_hours: 9 }),
    ];
    expect(daysOf(answer({ groups }), "queries")).toEqual([
      { day: "2026-01-10", value: 0 },
      { day: "2026-01-11", value: 7 },
      { day: "2026-01-12", value: 0 },
      { day: "2026-01-13", value: 2 },
    ]);
    expect(daysOf(answer({ groups }), "core").map((d) => d.value)).toEqual([0, null, 0, 1.5]);
  });

  it("ends before a range that ends at midnight", () => {
    const u = answer({ from: "2026-01-10T00:00:00Z", to: "2026-01-12T00:00:00Z" });
    expect(daysOf(u, "queries").map((d) => d.day)).toEqual(["2026-01-10", "2026-01-11"]);
  });

  it("counts the axis in the unit that fits the largest day", () => {
    expect(chartUnit("time", 7.2e12)).toEqual({ per: 3.6e12, unit: "h" });
    expect(chartUnit("cpu", 9e10).unit).toBe("min");
    expect(chartUnit("time", 5e9).unit).toBe("s");
    expect(chartUnit("read", 3 * 1024 ** 3)).toEqual({ per: 1024 ** 3, unit: "GiB" });
    expect(chartUnit("read", 0)).toEqual({ per: 1, unit: "bytes" });
    expect(chartUnit("core", 1e6)).toEqual({ per: 1, unit: "" });
    expect(chartUnit("cost", 5000, "EUR")).toEqual({ per: 100, unit: "" });
    expect(chartUnit("cost", 5000, "JPY")).toEqual({ per: 1, unit: "" });
  });

  it("writes figures in full", () => {
    expect(measureText(412.456, "core", "en")).toBe("412.46");
    expect(measureText(1234, "cost", "en", "EUR")).toBe("€12.34");
    expect(measureText(18240, "queries", "en")).toBe("18,240");
    expect(measureText(2048, "read", "en")).toBe("2 KiB");
  });

  it("draws a column with a square foot and never rounds more than its height", () => {
    expect(columnPath(10, 100, 50, 10)).toBe("M5,100V54Q5,50 9,50H11Q15,50 15,54V100Z");
    expect(columnPath(10, 100, 99, 10)).toContain("V100Q5,99 6,99");
  });
});
