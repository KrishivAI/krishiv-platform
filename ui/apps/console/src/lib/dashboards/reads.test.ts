// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { onlyReads } from "./reads.ts";

describe("onlyReads", () => {
  it.each([
    "SELECT 1",
    "  select * from t;  ",
    "-- delete the old ones by hand\nSELECT * FROM t",
    "/* insert */ WITH a AS (SELECT 1) SELECT * FROM a",
    "(SELECT 1) UNION (SELECT 2)",
    "FROM t SELECT a",
    "VALUES (1)",
    "SELECT 'delete; drop' AS a, `update`, updated_at, replace(b, 'x', 'y') FROM t",
    "SELECT 'it''s; an insert' AS a",
  ])("sends %j", (sql) => {
    expect(onlyReads(sql)).toBe(true);
  });
  it.each([
    "",
    "DELETE FROM t",
    "drop table t",
    "-- SELECT\nINSERT INTO t VALUES (1)",
    "/* a */ TRUNCATE TABLE t",
    "WITH a AS (SELECT 1) INSERT INTO t SELECT * FROM a",
    "with a as (select 1)\nmerge into t using a on true when matched then delete",
    "FROM a INSERT INTO t SELECT *",
    "SELECT 1; DROP TABLE t",
    "SELECT ';' AS a; DROP TABLE t",
    "CREATE TABLE t AS SELECT 1",
    "CALL system.expire()",
    "SET a = 1",
    // A comment ends at a carriage return too.
    "WITH a AS (SELECT 1) -- x\rINSERT INTO t SELECT * FROM a",
    // Comments inside comments: what follows the first end counts.
    "WITH a AS (SELECT 1) /* /* */ INSERT INTO t SELECT 1 */",
    "WITH a AS (SELECT 1) /* /* */ ' */ INSERT INTO t SELECT '1'",
    // Where a raw text ends is not known here, so nothing is taken for a text.
    "WITH a AS (SELECT r'\\') INSERT INTO t SELECT '1'",
    "SELECT r'\\'; DROP TABLE t --'",
  ])("does not send %j", (sql) => {
    expect(onlyReads(sql)).toBe(false);
  });
});
