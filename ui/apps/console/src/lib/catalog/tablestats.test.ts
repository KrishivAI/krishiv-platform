// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { bringsData, rowCount, rowsChart, wallClock, type StatsItem } from "./tablestats.ts";

const item = (over: Partial<StatsItem> = {}): StatsItem => ({
  id: 1,
  committed_at: "2026-12-13T12:00:00Z",
  snapshot_id: "7",
  inconsistent: false,
  moved: null,
  operation: "append",
  total_records: 100,
  added_records: 10,
  deleted_records: 0,
  total_position_deletes: 0,
  total_equality_deletes: 0,
  total_bytes: 2048,
  ...over,
});

describe("rowCount", () => {
  it("is the recorded total of a table without delete files, zero included", () => {
    expect(rowCount(item())).toEqual({ rows: 100 });
    expect(rowCount(item({ total_records: 0 }))).toEqual({ rows: 0 });
  });
  it.each([
    [{ total_position_deletes: 4 }, "deletes"],
    [{ total_equality_deletes: 1 }, "deletes"],
    [{ total_equality_deletes: 1, total_records: null }, "deletes"],
    [{ total_records: null }, "missing"],
    [{ total_position_deletes: null }, "missing"],
    [{ total_equality_deletes: undefined }, "missing"],
    [{ total_records: -1 }, "missing"],
    [{ inconsistent: true }, "inconsistent"],
  ] as const)("is unknown for %j", (over, unknown) => {
    expect(rowCount(item(over))).toEqual({ unknown });
  });
});

describe("bringsData", () => {
  it.each([
    ["append", null, true],
    ["overwrite", null, true],
    ["delete", null, true],
    ["replace", null, false],
    [null, null, false],
    ["append", "rollback", false],
    ["append", "forward", true],
  ])("%s moved %s: %s", (operation, moved, want) => {
    expect(bringsData(item({ operation, moved }))).toBe(want);
  });
});

describe("rowsChart", () => {
  it("runs oldest first and leaves a gap where the count is unknown", () => {
    const data = rowsChart(
      [
        item({ id: 3, committed_at: "2026-12-13T12:00:00Z", total_records: 30 }),
        item({ id: 2, committed_at: "2026-12-12T12:00:00Z", total_records: null }),
        item({ id: 1, committed_at: "2026-12-11T12:00:00Z", total_records: 10 }),
      ],
      "Rows",
      "UTC",
    );
    expect(data.series).toEqual([{ name: "Rows", values: [10, null, 30] }]);
    expect(data.at).toEqual([11, 12, 13].map((d) => Date.UTC(2026, 11, d, 12)));
  });
  it("shows the time of the person's zone", () => {
    expect(wallClock("2026-12-13T20:00:00Z", "Asia/Kolkata")).toBe(Date.UTC(2026, 11, 14, 1, 30));
    expect(wallClock("2026-12-13T00:00:05Z", "UTC")).toBe(Date.UTC(2026, 11, 13, 0, 0, 5));
  });
  it("does not run backwards when the clocks go back", () => {
    const { at } = rowsChart(
      [item({ committed_at: "2026-10-25T01:10:00Z" }), item({ committed_at: "2026-10-25T00:50:00Z" })],
      "Rows",
      "Europe/Berlin",
    );
    expect(at[1]).toBeGreaterThanOrEqual(at[0] ?? Infinity);
  });
});
