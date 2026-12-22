// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { fieldCounts, metricDefinition, withoutDefinition } from "./metricview.ts";

const counts = { spec_version: "1.1", dimension_count: 1, measure_count: 1 };
const full = {
  ...counts,
  source: { type: "asset", text: "main.sales.o", objects: [{ id: "t1", full_name: "main.sales.o" }] },
  filter: "x > 0",
  dimensions: [{ name: "Total", expr: "region" }],
  measures: [{ name: "Total", expr: "sum(x)" }],
  yaml: "version: 1.1",
};

describe("a metric view's definition", () => {
  it("gives each field its own column's type, a measure and a dimension of one name apart", () => {
    const d = metricDefinition(full, [
      { name: "total", type: "string", field: "Total" },
      { name: "Total", type: "bigint", field: "Total", measure: true },
    ]);
    expect(d?.dimensions).toEqual([{ name: "Total", expr: "region", type: "string", column: "total" }]);
    expect(d?.measures).toEqual([{ name: "Total", expr: "sum(x)", type: "bigint" }]);
    expect(d?.source).toEqual({ query: false, text: "main.sales.o", objects: full.source.objects });
    expect([d?.filter, d?.yaml]).toEqual(["x > 0", "version: 1.1"]);
  });

  it("is undefined without READ, where only the counts come", () => {
    expect(metricDefinition(counts)).toBeUndefined();
    expect(metricDefinition(undefined)).toBeUndefined();
    expect(fieldCounts(counts)).toEqual({ dimensions: 1, measures: 1 });
    expect(fieldCounts(undefined)).toEqual({ dimensions: 0, measures: 0 });
  });

  it("leaves out what is missing or of another shape", () => {
    expect(
      metricDefinition({
        source: { type: "sql", text: "SELECT 1", objects: [{ id: 3 }, null] },
        dimensions: "no",
        measures: [{ expr: "sum(x)" }, { name: "n" }],
      }),
    ).toEqual({
      dimensions: [],
      measures: [{ name: "n", expr: "" }],
      source: { query: true, text: "SELECT 1", objects: [] },
    });
  });

  it("keeps the definition out of the Details tab", () => {
    expect(withoutDefinition(full)).toEqual(counts);
  });
});
