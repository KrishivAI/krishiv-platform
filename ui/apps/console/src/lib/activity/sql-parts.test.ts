// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, test } from "vitest";
import { sqlParts } from "./sql-parts.ts";

const of = (sql: string, kind: string) => sqlParts(sql).flatMap((p) => (p.kind === kind ? [p.text] : []));

describe("sqlParts", () => {
  test("colours keywords and functions, and no column", () => {
    const sql = "SELECT region, sum(net) FROM sales.date t WHERE t.order > 10.5 AND a1 = 2";
    expect(of(sql, "word")).toEqual(["SELECT", "sum", "FROM", "WHERE", "AND"]);
    expect(of(sql, "number")).toEqual(["10.5", "2"]);
  });
  test("finds nothing inside quotes and comments", () => {
    const sql = "select 'from \\' where', \"in\", `select` -- from 1\n/* where\n2 */ from t";
    expect(of(sql, "word")).toEqual(["select", "from"]);
    expect(of(sql, "text")).toEqual(["'from \\' where'", '"in"']);
    expect(of(sql, "comment")).toEqual(["-- from 1", "/* where\n2 */"]);
    expect(of(sql, "number")).toEqual([]);
  });
  test("loses no character, also of a text that is cut off", () => {
    for (const sql of ["", "select 'open", "select /* open", "`open", "é = 1e5;\n\n", "größe > 3"])
      expect(
        sqlParts(sql)
          .map((p) => p.text)
          .join(""),
      ).toBe(sql);
  });
});
