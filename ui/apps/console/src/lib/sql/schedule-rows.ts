// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What a scheduled query does with its rows. A job keeps no rows of its own, so the query's last statement is written
// around: its rows replace a table's, are added to them, or fail the run. The engine writes only to a table that exists
// (it creates none in a catalog of the platform), and puts each column where its name is.

export const ROWS = ["replace", "add", "check"] as const;
export type Rows = (typeof ROWS)[number];

/** Comments and quoted text, in one pattern so that a `;` or a quote inside one starts nothing. */
const NOT_CODE = /--[^\n]*|\/\*[\s\S]*?\*\/|'(?:\\[\s\S]|[^'\\])*'|"(?:\\[\s\S]|[^"\\])*"|`[^`]*`/g;
/** The text with everything that is not code blanked out: each place stays where it is. */
const codeOf = (sql: string) => sql.replace(NOT_CODE, (s) => (/^(--|\/\*)/.test(s) ? " " : "x").padEnd(s.length));

/** The statements of a text, without their semicolons. A script (`BEGIN … END`) is one. */
export function statementsIn(sql: string): string[] {
  const code = codeOf(sql);
  if (/^\s*begin\b/i.test(code)) return [sql.trim()];
  const found: string[] = [];
  let from = 0;
  for (let i = 0; i <= code.length; i++) {
    if (i < code.length && code[i] !== ";") continue;
    if (code.slice(from, i).trim() !== "") found.push(sql.slice(from, i).trim());
    from = i + 1;
  }
  return found;
}

/** Whether a statement gives rows and writes nothing. */
export function givesRows(statement: string): boolean {
  const code = codeOf(statement);
  return /^[\s(]*(select|with|values|from|table)\b/i.test(code) && !/\b(insert|merge|update|delete)\s/i.test(code);
}

/** The statements a job runs for the text: the last one is written around when it gives rows. `table` is SQL text. */
export function scheduledStatements(sql: string, rows: Rows, table: string): string[] {
  const all = statementsIn(sql);
  const last = all.at(-1);
  if (last === undefined || !givesRows(last)) return all;
  // The query's own lines: a comment at its end must not take what follows with it.
  const around =
    rows === "check"
      ? `SELECT CASE WHEN count(*) > 0 THEN raise_error('The query returned rows') END AS checked FROM (\n${last}\n)`
      : `INSERT ${rows === "replace" ? "OVERWRITE" : "INTO"} ${table} BY NAME\n${last}`;
  return [...all.slice(0, -1), around];
}
