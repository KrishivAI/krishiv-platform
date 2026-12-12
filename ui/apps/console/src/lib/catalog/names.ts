// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// A tree name as SQL text for insert-at-cursor: each part is left bare when it is a plain identifier and
// back-quoted otherwise, a back quote inside doubled (Spark's quoted identifier). Parts are joined with dots:
// `cat.sch.tbl`. A plain-looking word that Spark's grammar keeps from being an identifier is quoted too.

const PLAIN = /^[A-Za-z_][A-Za-z0-9_]*$/;

/**
 * The words that are not identifiers in some Spark mode: reserved under `spark.sql.ansi.enabled` with
 * `enforceReservedKeywords` (every keyword outside `ansiNonReserved`) and the strict-non-reserved ones (never an
 * identifier). Taken from krishiv-engine `crates/krishiv-sql/src/keywords.rs` (classes `R` and `S`, checked there
 * against Spark 4.2's SqlBaseParser.g4). Quoting a word that did not need it is still valid SQL.
 */
const KEYWORDS = new Set([
  "ALL",
  "AND",
  "ANTI",
  "ANY",
  "AS",
  "AUTHORIZATION",
  "BOTH",
  "CALL",
  "CASE",
  "CAST",
  "CHECK",
  "COLLATE",
  "COLLATION",
  "COLLATIONS",
  "COLUMN",
  "CONSTRAINT",
  "CREATE",
  "CROSS",
  "CURRENT_DATE",
  "CURRENT_PATH",
  "CURRENT_SCHEMA",
  "CURRENT_TIME",
  "CURRENT_TIMESTAMP",
  "CURRENT_USER",
  "DISTINCT",
  "ELSE",
  "END",
  "ESCAPE",
  "EXCEPT",
  "EXECUTE",
  "FALSE",
  "FETCH",
  "FILTER",
  "FOR",
  "FOREIGN",
  "FROM",
  "FULL",
  "GRANT",
  "GROUP",
  "HAVING",
  "IN",
  "INNER",
  "INTERSECT",
  "INTO",
  "IS",
  "JOIN",
  "LATERAL",
  "LEADING",
  "LEFT",
  "MINUS",
  "NATURAL",
  "NOT",
  "NULL",
  "OFFSET",
  "ON",
  "ONLY",
  "OR",
  "ORDER",
  "OUTER",
  "OVERLAPS",
  "PRIMARY",
  "RECURSIVE",
  "REFERENCES",
  "RIGHT",
  "SELECT",
  "SEMI",
  "SESSION_USER",
  "SOME",
  "SQL",
  "TABLE",
  "THEN",
  "TIME",
  "TO",
  "TRAILING",
  "UNION",
  "UNIQUE",
  "UNKNOWN",
  "USER",
  "USING",
  "WHEN",
  "WHERE",
  "WITH",
  "WITHIN",
]);

/**
 * Words Spark reads as a literal where an expression is expected, whatever the keyword mode: `SELECT true FROM t`
 * is the Boolean, not the column `true`. FALSE and NULL are in KEYWORDS already.
 */
const LITERALS = new Set(["TRUE"]);

/** One identifier part, quoted when it is not plain, is a keyword or reads as a literal. */
export function quotePart(part: string): string {
  const word = part.toUpperCase();
  return PLAIN.test(part) && !KEYWORDS.has(word) && !LITERALS.has(word) ? part : `\`${part.replaceAll("`", "``")}\``;
}

/** A multi-part name, each part quoted as needed. */
export function qualified(...parts: string[]): string {
  return parts.map(quotePart).join(".");
}
