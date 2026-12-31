// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Whether a query can only read. A dashboard's own run uses a session that only reads, but a query that is not on it
// yet runs as a statement of the person, who may be allowed to write: so only a text that surely reads is sent. In
// doubt the answer is no.

/** Texts, names and comments without a backslash: with one, where a text ends depends on the engine's settings. */
const QUOTED = /'[^']*'|"[^"]*"|`[^`]*`|--[^\r\n]*|\/\*[^]*?\*\//g;

/** One statement that begins as a query does and has no word that writes, also not after `WITH` or `FROM`. */
export function onlyReads(sql: string): boolean {
  // The engine reads a comment inside a comment and this pattern does not: with one, nothing is taken away.
  const nested = sql.match(QUOTED)?.some((part) => part.startsWith("/*") && part.indexOf("/*", 1) > 0) ?? false;
  const code = nested || sql.includes("\\") ? sql : sql.replace(QUOTED, " ");
  return (
    /^[\s(]*(select|with|from|values|table)\b/i.test(code) &&
    !/;\s*\S/.test(code) &&
    !/\b(insert|update|delete|merge)\b/i.test(code)
  );
}
