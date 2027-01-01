// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { csvName, csvOf } from "./csv.ts";
import { rowsOf, type UsageBody, type UsageGroup } from "./model.ts";

const group = (over: Partial<UsageGroup>): UsageGroup => ({
  kind: "value",
  queries: 1,
  wall_ns: 0,
  cpu_ns: 0,
  bytes_scanned: 0,
  ...over,
});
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
