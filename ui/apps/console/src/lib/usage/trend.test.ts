// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { rowsOf, type UsageBody, type UsageGroup } from "./model.ts";
import { csvName, csvOf, driverGroup, driverOf, highest, shareOf, weeksOf } from "./trend.ts";

const group = (over: Partial<UsageGroup>): UsageGroup => ({
  kind: "value",
  queries: 1,
  wall_ns: 0,
  cpu_ns: 0,
  bytes_scanned: 0,
  ...over,
});
const compute = (id: string, core_hours: number, cost?: number) =>
  group({ compute: id, compute_name: id, compute_hours: 1, core_hours, cost });
function answer(groups: UsageGroup[], over: Partial<UsageBody> = {}): UsageBody {
  const sum = (of: (g: UsageGroup) => number | null | undefined) => groups.reduce((n, g) => n + (of(g) ?? 0), 0);
  const priced = groups.every((g) => g.cost != null);
  return {
    basis: "hours",
    from: "2026-01-08T00:00:00Z",
    to: "2026-01-15T00:00:00Z",
    group_by: "compute",
    groups,
    scope: "workspace",
    totals: {
      queries: groups.length,
      wall_ns: 0,
      cpu_ns: 0,
      bytes_scanned: 0,
      compute_hours: sum((g) => g.compute_hours),
      core_hours: sum((g) => g.core_hours),
      cost: priced ? sum((g) => g.cost) : null,
    },
    truncated: false,
    workspace_id: "ws_1",
    cores_missing_sizes: [],
    cost_missing_sizes: [],
    is_final: true,
    job_attribution: { task_kinds: [] },
    not_metered_computes: [],
    ...over,
  } as unknown as UsageBody;
}

describe("the two weeks", () => {
  it("are whole UTC days that end before today", () => {
    expect(weeksOf(Date.parse("2026-01-15T10:30:00Z"))).toEqual({
      last: { from: "2026-01-08T00:00:00.000Z", to: "2026-01-15T00:00:00.000Z" },
      before: { from: "2026-01-01T00:00:00.000Z", to: "2026-01-08T00:00:00.000Z" },
    });
  });
  it("are compared by compute where the group's rows do not grow by themselves", () => {
    expect(["person", "agent", "job", "compute"].map((g) => driverGroup(g as "person"))).toEqual([
      "person",
      "agent",
      "job",
      "compute",
    ]);
    expect([driverGroup("day"), driverGroup("team"), driverGroup("tag:cost_center")]).toEqual([
      "compute",
      "compute",
      "compute",
    ]);
  });
});

describe("what grew most", () => {
  it("is the largest rise, not the largest figure, and a new row counts from nothing", () => {
    const before = answer([compute("big", 100, 1000), compute("small", 10, 100)]);
    const last = answer([compute("big", 101, 1010), compute("small", 30, 300), compute("new", 15, 150)]);
    const found = driverOf(last, before, "compute");
    expect([found?.row.name, found?.measure, found?.rise]).toEqual(["small", "cost", 200]);
  });
  it("goes by core hours while a rate is missing in either week", () => {
    const before = answer([compute("a", 10)]);
    const last = answer([compute("a", 14, 140)]);
    expect(driverOf(last, before, "compute")).toMatchObject({ measure: "core", rise: 4 });
    const missing = answer([compute("a", 14, 140)], { cost_missing_sizes: ["large"] });
    expect(driverOf(missing, answer([compute("a", 10, 100)]), "compute")).toMatchObject({ measure: "core" });
  });
  it("is nothing while the hours are not whole, and nothing for a small rise or a fall", () => {
    const before = answer([compute("a", 100, 100)]);
    const last = answer([compute("a", 200, 200)]);
    expect(driverOf({ ...last, truncated: true }, before, "compute")).toBeUndefined();
    expect(driverOf(last, { ...before, cores_missing_sizes: ["large"] }, "compute")).toBeUndefined();
    expect(driverOf(answer([compute("a", 104, 104)]), before, "compute")).toBeUndefined();
    expect(driverOf(answer([compute("a", 50, 50)]), before, "compute")).toBeUndefined();
  });
  it("is nothing when the week before had no use to compare with", () => {
    const last = answer([compute("a", 200, 200)]);
    expect(driverOf(last, answer([]), "compute")).toBeUndefined();
    expect(driverOf(last, answer([compute("a", 0, 0)]), "compute")).toBeUndefined();
  });
  it("never names free time or work that belongs to nobody", () => {
    const last = answer([group({ kind: "idle", core_hours: 90, cost: 90 }), group({ core_hours: 50, cost: 50 })]);
    expect(driverOf(last, answer([compute("a", 1, 1)]), "compute")).toBeUndefined();
  });
});

describe("the share of the highest", () => {
  const rows = rowsOf(
    [compute("a", 40), compute("b", 10), group({ kind: "idle", core_hours: 900 }), group({ compute: "c" })],
    "compute",
  );
  const share = (name: string) =>
    shareOf(
      rows.find((r) => r.name === name)!,
      "core",
      highest(rows, "core"),
    );
  it("leaves free time out of the highest and gives it none", () => {
    expect(highest(rows, "core")).toBe(40);
    expect([share("a"), share("b"), share("c")]).toEqual([100, 25, undefined]);
    expect(
      shareOf(
        rows.find((r) => r.figures.kind === "idle")!,
        "core",
        40,
      ),
    ).toBeUndefined();
  });
  it("is none when nothing was used", () => {
    expect(shareOf(rows[0]!, "cost", 0)).toBeUndefined();
    expect(highest([], "core")).toBe(0);
  });
});

describe("the file", () => {
  const lines = (groups: UsageGroup[]) => {
    const u = answer(groups);
    return csvOf(rowsOf(groups, "person"), "Person", u).replace("\uFEFF", "").trimEnd().split("\r\n");
  };
  it("has plain numbers with the unit in the header", () => {
    const [head, row] = lines([
      group({
        person: "usr_1",
        person_name: "Asha Rao",
        queries: 1200,
        wall_ns: 1_500_000_000,
        bytes_scanned: 2048,
        core_hours: 1.5,
        cost: 7,
      }),
    ]);
    expect(head).toMatch(/^Person,ID,Queries,Time \(seconds\),CPU time \(seconds\),Data read \(bytes\)/);
    expect(row).toMatch(/^Asha Rao,usr_1,1200,1\.5,0,2048,/);
  });
  it("runs no name as a formula and keeps a comma and a quote in their cell", () => {
    const named = (person_name: string) => lines([group({ person: "u", person_name })])[1]!;
    expect(named("=1+1")).toMatch(/^'=1\+1,u,/);
    expect(named("@sum")).toMatch(/^'@sum,/);
    expect(named(" -2")).toMatch(/^' -2,/);
    expect(named('Rao, "A"')).toMatch(/^"Rao, ""A""",u,/);
    expect(named('=HYPERLINK("x","y")')).toMatch(/^"'=HYPERLINK\(""x"",""y""\)",/);
  });
  it("is named after the workspace, the group and the days", () => {
    expect(csvName("acme", "tag:cost_center", answer([]))).toBe("usage-acme-tag-cost_center-2026-01-08-2026-01-15.csv");
    expect(csvName("acme", "day", answer([], { truncated: true }))).toBe(
      "usage-acme-day-2026-01-08-2026-01-15-partial.csv",
    );
  });
});
