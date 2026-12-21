// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The SQL editor's language support, loaded after the editor shows: Spark SQL highlighting. Its own chunk, so the
// editor's first paint stays in budget.
import { sql, SQLDialect, StandardSQL } from "@codemirror/lang-sql";
import type { Extension } from "@codemirror/state";

/**
 * Spark SQL's lexical rules for highlighting (parse errors come from the server): back quotes delimit an identifier
 * (`` `a.b` `` is one name), double quotes a string as single quotes do, and a backslash escapes in a string.
 */
export const sparkSql = SQLDialect.define({
  ...StandardSQL.spec,
  identifierQuotes: "`",
  doubleQuotedStrings: true,
  backslashEscapes: true,
});

export function sqlSupport(): Extension[] {
  return [sql({ dialect: sparkSql })];
}
