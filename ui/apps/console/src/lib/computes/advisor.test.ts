// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
import { describe, expect, it } from "vitest";
import { filterTables, ranked, share, type TableAdvice } from "./advisor";

const col = (rank: number, column_name: string) => ({
  rank,
  column_name,
  column_queries: 10,
  partitions: 30,
  pruned_fraction: 0.5,
});
const T: TableAdvice[] = [
  { table_name: "lake.sales.orders", table_queries: 40, columns: [col(2, "region"), col(1, "order_date")] },
  { table_name: "lake.fleet.Readings", table_queries: 12, columns: [] },
];

describe("Advisor rows (ListPartitionAdvice)", () => {
  it("filters on the table name, case ignored", () => {
    expect(filterTables(T, " readings ").map((t) => t.table_name)).toEqual(["lake.fleet.Readings"]);
    expect(filterTables(T, "")).toHaveLength(2);
  });
  it("puts rank 1 first whatever the answer's order", () => {
    const r = ranked(T[0] as TableAdvice);
    expect(r.best?.column_name).toBe("order_date");
    expect(r.others.map((c) => c.column_name)).toEqual(["region"]);
    expect(ranked(T[1] as TableAdvice)).toEqual({ best: undefined, others: [] });
  });
  it("writes the share skipped as a percent", () => {
    expect(share(0.42, "en")).toBe("42%");
    expect(share(0.005, "en")).toBe("0.5%");
    expect(share(0.0001, "en")).toBe("<0.1%");
    expect(share(0, "en")).toBe("0%");
  });
});
