// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { change, chartData, columnIndex, numberData, wallTime, type Rows } from "./rows.ts";
import { barPath, DAY, linePath, nearest, timeTicks, valueScale } from "./scale.ts";

const rows = (columns: [string, string][], cells: Rows["rows"], more = false): Rows => ({
  columns: columns.map(([name, type]) => ({ name, type, nullable: true })),
  rows: cells,
  more,
});

describe("rows", () => {
  it("finds a column exactly, then without regard to case", () => {
    const { columns } = rows(
      [
        ["A", "int"],
        ["a", "int"],
        ["Total", "int"],
      ],
      [],
    );
    expect([columnIndex(columns, "a"), columnIndex(columns, "total"), columnIndex(columns, "no")]).toEqual([1, 2, -1]);
  });

  it("keeps a timestamp's own wall clock", () => {
    expect(wallTime("2026-11-01T08:30:00+05:30")).toBe(Date.UTC(2026, 10, 1, 8, 30));
    expect(wallTime("2026-11-01")).toBe(Date.UTC(2026, 10, 1));
    expect(wallTime("soon")).toBeNull();
  });

  it("compares a number with the second row only when there are two", () => {
    expect(numberData(rows([["n", "bigint"]], [["12"], ["10"]]), "n")).toEqual({ value: 12, text: "12", before: 10 });
    expect(numberData(rows([["n", "bigint"]], [["12"], ["10"]], true), "n")).toMatchObject({ before: null });
    expect(numberData(rows([["n", "bigint"]], []), "n")).toBe("empty");
    expect(numberData(rows([["n", "bigint"]], []), "x")).toBeNull();
    expect(change(5, 0)).toEqual({ way: "up", share: null, by: 5 });
  });

  it("sorts a line by time, keeps gaps, and names a missing column", () => {
    const r = rows(
      [
        ["day", "date"],
        ["n", "int"],
      ],
      [
        ["2026-11-02", 2],
        ["2026-11-01", null],
        [null, 9],
      ],
    );
    expect(chartData(r, "day", ["n"], true)).toMatchObject({
      axis: "time",
      clock: false,
      series: [{ values: [null, 2] }],
    });
    expect(chartData(r, "day", ["n"], false)).toMatchObject({
      axis: "name",
      names: ["2026-11-02", "2026-11-01", "NULL"],
    });
    expect(chartData(r, "day", ["gone"], true)).toEqual({ missing: "gone" });
  });

  it("draws eight series and counts the rest", () => {
    const names = Array.from({ length: 10 }, (_, i) => `s${i}`);
    const r = rows([["x", "int"], ...names.map((n): [string, string] => [n, "int"])], [[1, ...names.map(() => 1)]]);
    const c = chartData(r, "x", names, true);
    expect("series" in c && [c.series.length, c.hidden]).toEqual([8, 2]);
  });
});

describe("scales", () => {
  it("covers the values with round ticks", () => {
    const s = valueScale([3, 97], 4, true);
    expect(s.min).toBe(0);
    expect(s.max).toBeGreaterThanOrEqual(97);
    for (const flat of [[], [0], [5, 5], [-3]]) {
      const f = valueScale(flat, 4);
      expect(f.max).toBeGreaterThan(f.min);
      expect(f.ticks.length).toBeGreaterThan(1);
    }
  });

  it("puts time ticks on whole days", () => {
    const from = Date.UTC(2026, 10, 1);
    const ticks = timeTicks(from, from + 7 * DAY, 7);
    expect(ticks.length).toBeGreaterThan(2);
    expect(ticks.every((t) => t % DAY === 0)).toBe(true);
  });

  it("breaks a line at a gap and rounds a bar's data end only", () => {
    expect(
      linePath([
        { x: 0, y: 1 },
        { x: 1, y: null },
        { x: 2, y: 3 },
      ]),
    ).toBe("M0.0 1.0M2.0 3.0");
    expect(barPath(0, 100, 0, 20)).toContain("H96.0Q100.0 0.0 100.0 4.0");
    expect(nearest([0, 10, 20], 14)).toBe(1);
  });
});
