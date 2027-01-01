// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import {
  figureOf,
  hourColumns,
  measuresOf,
  monthText,
  parseView,
  rangeOf,
  rowsOf,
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
    expect(viewSearch({ period: "month", by: "person" })).toBe("");
    const view = { period: "last", by: "compute" } as const;
    expect(viewSearch(view)).toBe("?period=last&by=compute");
    expect(parseView(new URLSearchParams(viewSearch(view)))).toEqual(view);
  });
  it("takes the default for a value it does not know", () => {
    expect(parseView(new URLSearchParams("period=year&by=city"))).toEqual({ period: "month", by: "person" });
    expect(parseView(new URLSearchParams("by=tag:Cost-Center")).by).toBe("person");
  });
  it("keeps a cost tag's key", () => {
    const view = { period: "month", by: "tag:cost_center" } as const;
    expect(parseView(new URLSearchParams(viewSearch(view)))).toEqual(view);
  });
});

describe("a period's range", () => {
  it("takes whole UTC months, over a year's end too", () => {
    expect(rangeOf("month", NOW)).toEqual({ from: "2026-01-01T00:00:00.000Z", to: "2026-01-15T10:30:00.000Z" });
    expect(rangeOf("last", NOW)).toEqual({ from: "2025-12-01T00:00:00.000Z", to: "2026-01-01T00:00:00.000Z" });
  });
  it("is never empty at a month's first moment", () => {
    const r = rangeOf("month", Date.parse("2026-02-01T00:00:00Z"));
    expect(Date.parse(r.to)).toBeGreaterThan(Date.parse(r.from));
  });
  it("is named by its month in UTC", () => {
    expect(monthText("2025-12-01T00:00:00Z", "en")).toBe("December");
  });
});

describe("a period whose hours are no longer kept", () => {
  it("has no teams and tags, and still has people", () => {
    // Last month began 45 days before this moment; the hours are kept for 35.
    expect(tooOld({ period: "last", by: "team" }, NOW)).toBe(true);
    expect(tooOld({ period: "last", by: "tag:cost_center" }, NOW)).toBe(true);
    expect(tooOld({ period: "last", by: "person" }, NOW)).toBe(false);
    expect(tooOld({ period: "month", by: "team" }, NOW)).toBe(false);
  });
  it("still has them for last month in a month's first days", () => {
    expect(tooOld({ period: "last", by: "team" }, Date.parse("2026-01-03T00:00:00Z"))).toBe(false);
  });
});

describe("the columns from compute hours", () => {
  const answer = (totals: object, groups: UsageGroup[] = []) =>
    ({ totals: group(totals), groups }) as unknown as UsageBody;
  it("are there only when the answer has a value, zero included", () => {
    expect(hourColumns(answer({ compute_hours: null }))).toEqual({ compute: false, core: false, cost: false });
    expect(hourColumns(answer({ compute_hours: 0, core_hours: 0 }))).toEqual({
      compute: true,
      core: true,
      cost: false,
    });
    expect(hourColumns(answer({}, [group({ cost: 12 })])).cost).toBe(true);
  });
});

describe("the rows", () => {
  it("come by queries, most first, then the queries without such a key", () => {
    const rows = rowsOf(
      [
        group({ queries: 2, job: "job_1" }),
        group({ kind: "none", queries: 9, job: null }),
        group({ queries: 5, job: "job_2" }),
      ],
      "job",
    );
    expect(rows.map((r) => [r.name, r.known])).toEqual([
      ["job_2", true],
      ["job_1", true],
      ["Not from a job", false],
    ]);
  });
  it("show a person's name, an unknown one with their id, and what is not a person", () => {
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
      ["nightly", "Service account"],
      ["Unknown person", "usr_gone"],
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
  it("come by core hours for a team, with what is no team last", () => {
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
      ["analytics", true],
      ["Compute time without queries", false],
      ["No team", false],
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

describe("the figures", () => {
  const answer = (totals: object) => ({ totals: group(totals), groups: [] }) as unknown as UsageBody;
  it("are only those the answer has", () => {
    expect(measuresOf(answer({}))).toEqual(["queries", "time", "cpu", "read"]);
    expect(measuresOf(answer({ core_hours: 1, cost: 2 }))).toContain("cost");
  });
  it("tell a figure of 0 from one that is not known", () => {
    expect(figureOf(group({ core_hours: 0 }), "core")).toBe(0);
    expect(figureOf(group({}), "core")).toBeNull();
  });
});
