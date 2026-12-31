// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { givesRows, scheduledStatements, statementsIn } from "./schedule-rows.ts";

describe("statementsIn", () => {
  it("splits at semicolons, not at those in strings, names and comments", () => {
    expect(statementsIn("SELECT ';' AS a; -- one; two\nSELECT `a;b` /* ; */ FROM t;\n")).toEqual([
      "SELECT ';' AS a",
      "-- one; two\nSELECT `a;b` /* ; */ FROM t",
    ]);
  });
  it("drops what holds only a comment, and keeps a script whole", () => {
    expect(statementsIn("SELECT 1; -- the end")).toEqual(["SELECT 1"]);
    expect(statementsIn("")).toEqual([]);
    expect(statementsIn("BEGIN SELECT 1; SELECT 2; END")).toEqual(["BEGIN SELECT 1; SELECT 2; END"]);
  });
});

describe("givesRows", () => {
  it.each(["SELECT 1", "-- why\nwith a as (select 1) select * from a", "(SELECT 1) UNION (SELECT 2)", "VALUES (1)"])(
    "is so for %s",
    (sql) => expect(givesRows(sql)).toBe(true),
  );
  it.each(["INSERT INTO t SELECT 1", "WITH a AS (SELECT 1) INSERT INTO t SELECT * FROM a", "DELETE FROM t", "USE x"])(
    "is not so for %s",
    (sql) => expect(givesRows(sql)).toBe(false),
  );
  it("does not read a word in a string or a name as a write", () => {
    expect(givesRows("SELECT 'delete from t', `insert into` FROM t")).toBe(true);
  });
});

describe("scheduledStatements", () => {
  it("replaces a table's rows, or adds to them, by column name", () => {
    expect(scheduledStatements("SELECT 1 AS a;", "replace", "main.reports.t")).toEqual([
      "INSERT OVERWRITE main.reports.t BY NAME\nSELECT 1 AS a",
    ]);
    expect(scheduledStatements("SELECT 1 AS a", "add", "main.reports.t")).toEqual([
      "INSERT INTO main.reports.t BY NAME\nSELECT 1 AS a",
    ]);
  });
  it("fails the run on a row, also when the query ends in a comment", () => {
    expect(scheduledStatements("SELECT 1 -- all", "check", "")).toEqual([
      "SELECT CASE WHEN count(*) > 0 THEN raise_error('The query returned rows') END AS checked FROM (\nSELECT 1 -- all\n)",
    ]);
  });
  it("writes around the last statement only, and leaves a text that writes by itself as it is", () => {
    expect(scheduledStatements("USE main.a; SELECT 1 AS a", "add", "main.a.t")).toEqual([
      "USE main.a",
      "INSERT INTO main.a.t BY NAME\nSELECT 1 AS a",
    ]);
    expect(scheduledStatements("INSERT INTO t SELECT 1", "replace", "main.a.t")).toEqual(["INSERT INTO t SELECT 1"]);
  });
});
