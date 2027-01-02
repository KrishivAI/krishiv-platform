// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import {
  atLimit,
  backUntil,
  columnTypes,
  copyBody,
  diffLine,
  endedUnused,
  onDay,
  readsChanged,
  rowsText,
  schemasOf,
  stageOf,
  type TableDiff,
} from "./copies.ts";
import type { PipelineRun } from "./runs.ts";

const NOW = Date.parse("2026-11-28T17:41:00Z");
const run = (state: string) => ({ id: state, state }) as PipelineRun;
const diff = (extra: Partial<TableDiff>): TableDiff => ({ name: "a.b.t", change: "unchanged", columns: [], ...extra });

describe("what is asked for", () => {
  it("names tables only when they were chosen, and a part only when one was", () => {
    expect(copyBody("changed", ["x"], undefined)).toEqual({ isolate: "per-user" });
    expect(copyBody("chosen", ["x"], 10)).toEqual({ isolate: "per-user", select: ["x"], sample: 10 });
    expect(copyBody("all", ["x"], 1)).toEqual({ isolate: "per-user", full: true, sample: 1 });
  });
});

describe("where a copy is", () => {
  it("is being made while its operation or its first update goes on", () => {
    expect(stageOf(false, [], { state: "pending" })).toBe("making");
    expect(stageOf(true, [run("running")], { state: "succeeded" })).toBe("making");
  });
  it("has nothing built before its first deploy, unless that failed", () => {
    expect(stageOf(false, [], undefined)).toBe("fresh");
    expect(stageOf(false, [], { state: "succeeded" })).toBe("fresh");
    expect(stageOf(false, [], { state: "failed" })).toBe("broken");
  });
  it("stays built when a later update runs or fails", () => {
    expect(stageOf(true, [run("running"), run("completed")], undefined)).toBe("built");
    expect(stageOf(true, [run("failed"), run("completed")], undefined)).toBe("built");
    expect(stageOf(true, [run("failed")], undefined)).toBe("broken");
  });
});

describe("its days", () => {
  it("has the year only when it is another one", () => {
    expect(onDay("2026-12-05T09:00:00Z", NOW, "en-GB")).toBe("5 December");
    expect(onDay("2027-01-13T09:00:00Z", NOW, "en-GB")).toBe("13 January 2027");
    expect(onDay("nonsense", NOW, "en-GB")).toBe("");
  });
  it("cannot be kept past its ninetieth day", () => {
    const made = { created_at: "2026-09-01T00:00:00Z" };
    expect(atLimit(made, { expires_at: "2026-11-30T00:00:00Z" })).toBe(true);
    expect(atLimit(made, { expires_at: "2026-11-29T00:00:00Z" })).toBe(false);
  });
  it("comes back within seven days", () => {
    expect(backUntil("2026-11-27T10:00:00Z", NOW)).toBe("2026-12-04T10:00:00.000Z");
    expect(backUntil("2026-11-20T10:00:00Z", NOW)).toBeUndefined();
  });
  it("says that nobody updated it only when that ended it", () => {
    const copy = {
      of: "pl_orders",
      kind: "per_user",
      last_update_at: "2026-11-13T10:00:00Z",
      expires_at: "2026-11-27T10:00:00Z",
    };
    expect(endedUnused({ deleted_at: "2026-11-27T10:05:00Z" }, copy)).toBe(true);
    expect(endedUnused({ deleted_at: "2026-11-20T10:05:00Z" }, copy)).toBe(false);
    expect(
      endedUnused({ deleted_at: "2026-11-27T10:05:00Z" }, { ...copy, last_update_at: "2026-11-01T10:00:00Z" }),
    ).toBe(false);
  });
});

describe("how a table differs", () => {
  it("says the change and how many columns differ", () => {
    const columns = [{ name: "x", change: "added" }] as TableDiff["columns"];
    expect(diffLine(diff({ change: "definition_changed", columns }))).toBe("Query changed, 1 column differs");
    expect(diffLine(diff({ change: "something_new" as TableDiff["change"] }))).toBe("Changed");
  });
  it("names the changed table that an unchanged one reads", () => {
    const prices = diff({ name: "m.s.prices", copy: "m.c.prices", change: "definition_changed" });
    const spread = diff({ name: "m.s.spread", copy: "m.c.spread" });
    const graph = {
      version: 1,
      hidden: false,
      datasets: [
        { name: "m.c.prices", kind: "materialized_view", reads: [{ name: "m.s.raw", dataset: false }] },
        { name: "m.c.spread", kind: "materialized_view", reads: [{ name: "m.c.prices", dataset: true }] },
        { name: "tmp", kind: "temporary_view", reads: [] },
      ],
    } as Parameters<typeof schemasOf>[0];
    const reads = readsChanged(spread, [prices, spread], graph);
    expect(diffLine(spread, reads)).toBe("Same query, but it reads m.s.prices");
    expect(readsChanged(prices, [prices, spread], graph)).toBeUndefined();
    expect(schemasOf(graph)).toEqual(["m.c"]);
  });
  it("compares rows only when both counts are known", () => {
    expect(rowsText(diff({ rows: { copy: 9120, production: 9125 } }))).toBe("5 rows fewer");
    expect(rowsText(diff({ rows: { copy: 2, production: 1 } }))).toBe("1 row more");
    expect(rowsText(diff({ rows: { copy: 2, production: 2 } }))).toBe("Same number of rows");
    expect(rowsText(diff({ rows: { copy: 2 } }))).toBeUndefined();
  });
  it("shortens a nested type to its kind", () => {
    const of = (copy_type?: unknown, production_type?: unknown) =>
      columnTypes({ name: "x", change: "type_changed", copy_type, production_type } as TableDiff["columns"][number]);
    expect(of("double", "decimal(10, 2)")).toBe("double, was decimal(10, 2)");
    expect(of({ type: "list", element: "int" })).toBe("list");
    expect(of(undefined, "string")).toBe("was string");
  });
});
