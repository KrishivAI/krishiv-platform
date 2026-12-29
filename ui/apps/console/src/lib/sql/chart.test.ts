// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import type { Column, Rows } from "#lib/dashboards/rows.ts";
import { names, resultChart, valuesFor } from "./chart.ts";

const col = (name: string, type: string): Column => ({ name, type, nullable: true });
const result = (columns: Column[], rows: unknown[][], more = false): Rows => ({ columns, rows, more });
const none = { x: "", y: "" };

describe("the chart of a result", () => {
  it("draws bars over names, with the first number as the value", () => {
    const c = resultChart(
      result(
        [col("n", "bigint"), col("region", "string")],
        [
          ["3", "eu"],
          ["1", "us"],
        ],
      ),
      none,
    );
    expect(c).toMatchObject({ x: "region", y: "n", lines: false, first: null });
    expect(c?.data.names).toEqual(["eu", "us"]);
    expect(c?.data.series).toEqual([{ name: "n", values: [3, 1] }]);
  });

  it("draws a line over a time, in the order of the time", () => {
    const c = resultChart(
      result(
        [col("day", "date"), col("n", "int")],
        [
          ["2026-12-02", 2],
          ["2026-12-01", 1],
        ],
      ),
      none,
    );
    expect(c).toMatchObject({ x: "day", y: "n", lines: true });
    expect(c?.data.series[0]?.values).toEqual([1, 2]);
  });

  it("puts the first of two numbers across and the second up", () => {
    const columns = [col("year", "int"), col("total", "decimal(10,2)")];
    const rows = [
      [2025, "10.5"],
      [2026, "12.5"],
    ];
    expect(resultChart(result(columns, rows), none)).toMatchObject({ x: "year", y: "total", lines: true });
  });

  it("draws one point as a bar", () => {
    expect(resultChart(result([col("day", "date"), col("n", "int")], [["2026-12-01", 1]]), none)?.lines).toBe(false);
  });

  it("follows the columns chosen, and guesses again when the next result lacks them", () => {
    const columns = [col("region", "string"), col("id", "int"), col("amount", "double")];
    const r = result(columns, [["eu", 7, 1.5]]);
    expect(resultChart(r, { x: "", y: "amount" })).toMatchObject({ x: "region", y: "amount" });
    expect(resultChart(r, { x: "id", y: "id" })).toMatchObject({ x: "id", y: "amount" });
    expect(resultChart(r, { x: "gone", y: "gone" })).toMatchObject({ x: "region", y: "id" });
  });

  it("has none without a number, or with nothing to put the number against", () => {
    expect(resultChart(result([col("a", "string"), col("b", "string")], [["x", "y"]]), none)).toBeNull();
    expect(resultChart(result([col("n", "bigint")], [["1"]]), none)).toBeNull();
    expect(resultChart(result([], []), none)).toBeNull();
  });

  it("says how many rows it draws when there are more", () => {
    const columns = [col("name", "string"), col("n", "int")];
    const rows = Array.from({ length: 60 }, (_, i) => [`r${i}`, i]);
    const c = resultChart(result(columns, rows), none);
    expect(c?.first).toBe(50);
    expect(c?.data.names).toHaveLength(50);
    expect(resultChart(result(columns, rows.slice(0, 3), true), none)?.first).toBe(3);
  });

  it("offers each name once, and as a value only the numbers that are not across", () => {
    const columns = [col("id", "int"), col("n", "int"), col("n", "int"), col("s", "string")];
    expect(names(columns)).toEqual(["id", "n", "s"]);
    expect(valuesFor(columns, "id")).toEqual(["n"]);
  });

  it("reads a name that comes twice as its first column, the one drawn", () => {
    const columns = [col("n", "string"), col("n", "int"), col("v", "int")];
    expect(valuesFor(columns, "v")).toEqual([]);
    expect(valuesFor(columns, "n")).toEqual(["v"]);
    expect(resultChart(result(columns, [["a", 1, 2]]), { x: "", y: "n" })).toMatchObject({ x: "n", y: "v" });
  });
});
