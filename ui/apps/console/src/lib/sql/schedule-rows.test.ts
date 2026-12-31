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
  it("reads comments as the engine does: they nest, a hint in one does not, and an open one takes the rest", () => {
    expect(statementsIn("SELECT 1 /* a /* b; */ c; */ AS x; SELECT 2")).toEqual([
      "SELECT 1 /* a /* b; */ c; */ AS x",
      "SELECT 2",
    ]);
    expect(statementsIn("SELECT 1 /* a /*+ b; */; SELECT 2")).toEqual(["SELECT 1 /* a /*+ b; */", "SELECT 2"]);
    expect(statementsIn("SELECT 1 /* a; /* b; */ c;")).toEqual(["SELECT 1 /* a; /* b; */ c;"]);
    expect(statementsIn("SELECT 1 -- a \\\n; b\n; SELECT 2")).toEqual(["SELECT 1 -- a \\\n; b", "SELECT 2"]);
  });
  it("reads what a hint holds as code: a name in it starts no comment", () => {
    expect(statementsIn("SELECT /*+ BROADCAST(`a/*b`) */ 1; SELECT 2")).toEqual([
      "SELECT /*+ BROADCAST(`a/*b`) */ 1",
      "SELECT 2",
    ]);
    expect(statementsIn("SELECT /*+ BROADCAST(a /* b; */) */ 1; SELECT 2")).toHaveLength(2);
    expect(givesRows("WITH a AS (SELECT 1) /*+ x */ SELECT /*+ BROADCAST(a) */ * FROM a")).toBe(true);
  });
  it("does not split in a dollar-quoted or raw string", () => {
    expect(statementsIn("SELECT $a$;'$a$; SELECT 2")).toEqual(["SELECT $a$;'$a$", "SELECT 2"]);
    expect(statementsIn("SELECT r'\\'; SELECT 2")).toEqual(["SELECT r'\\'", "SELECT 2"]);
  });
  it.each([
    "BEGIN SELECT 1; SELECT 2; END",
    "my_script: BEGIN SELECT 1; BEGIN SELECT 2; END; SELECT 3; END my_script",
    "BEGIN IF x THEN SELECT 1; ELSE BEGIN SELECT 2; END; END IF; SELECT 3; END",
    "BEGIN SELECT CASE WHEN a THEN 1 END; WHILE x DO SELECT 1; END WHILE; END",
    "BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION BEGIN SELECT 1; END; SELECT 2; END",
    "BEGIN SELECT begin, end FROM t; SELECT 2; END",
    "BEGIN SELECT CASE WHEN flag THEN 1 ELSE begin END FROM t; SELECT 2; END",
    "BEGIN SELECT CASE WHEN a THEN CASE b WHEN 1 THEN begin + 1 END ELSE end END, begin FROM t; SELECT 2; END",
    "BEGIN CASE WHEN x THEN BEGIN SELECT 1; END; ELSE BEGIN END; END CASE; SELECT 2; END",
    "BEGIN SELECT case FROM t; IF x THEN BEGIN SELECT 1; END; END IF; END",
    "BEGIN END",
  ])("keeps a script whole after another statement and before one: %s", (script) => {
    expect(statementsIn(`USE main.sales; ${script}; SELECT 9`)).toEqual(["USE main.sales", script, "SELECT 9"]);
  });
  it("reads begin and end as names outside a script", () => {
    expect(statementsIn("SELECT begin FROM t; SELECT CASE WHEN a THEN begin END; SELECT 3")).toHaveLength(3);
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
  it.each([
    "SELECT delete FROM t",
    "SELECT update AS merge, insert FROM changes",
    "WITH a AS (SELECT delete FROM t) SELECT update FROM a",
    "WITH a AS (SELECT 1) (SELECT * FROM a)",
    "WITH a (x) AS (SELECT 1), b AS (SELECT 2) SELECT max(x) merge FROM a",
    "WITH x AS (SELECT 1 AS insert) SELECT insert overwrite FROM x",
    "WITH x AS (SELECT 1 AS insert) FROM x SELECT insert overwrite",
    "WITH x AS (SELECT 1), insert AS (SELECT 2) SELECT * FROM x, insert overwrite",
    "FROM a, insert overwrite SELECT 1",
  ])("reads a command's word as a name in %s", (sql) => expect(givesRows(sql)).toBe(true));
  it.each([
    "WITH a AS (SELECT 1), b AS (SELECT 2)\nMERGE INTO t USING a ON true WHEN MATCHED THEN DELETE",
    "FROM s INSERT OVERWRITE TABLE t SELECT *",
    "WITH a AS (SELECT 1) FROM a INSERT INTO t SELECT *",
    "WITH a (x) AS (SELECT 1), select AS (SELECT 2) INSERT INTO t SELECT * FROM a",
    "FROM s JOIN u ON s.a = u.a WHERE s.a > 1 INSERT INTO t SELECT * INSERT INTO v SELECT *",
  ])("finds the command in %s", (sql) => expect(givesRows(sql)).toBe(false));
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
