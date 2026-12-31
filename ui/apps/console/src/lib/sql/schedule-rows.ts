// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What a scheduled query does with its rows. A job keeps no rows of its own, so the query's last statement is written
// around: its rows replace a table's, are added to them, or fail the run. The engine writes only to a table that exists
// (it creates none in a catalog of the platform), and puts each column where its name is.

export const ROWS = ["replace", "add", "check"] as const;
export type Rows = (typeof ROWS)[number];

/** Comments and quoted text, in one pattern so that a `;` or a quote inside one starts nothing. Of a block comment only
 * its start: they nest, which no pattern can follow. */
const NOT_CODE =
  /--(?:\\\n|[^\r\n])*|\/\*|\b[rR](?:'[^']*'|"[^"]*")|'(?:\\[\s\S]|[^'\\])*'|"(?:\\[\s\S]|[^"\\])*"|`[^`]*`|\$([A-Za-z]*)\$[\s\S]*?\$\1\$/g;

/** Where the block comment starting at `at` ends, as the engine reads it: an inner one nests, a hint (`/*+`) does not. */
function commentEnd(sql: string, at: number): number {
  let depth = 1;
  let i = at + 2;
  while (depth > 0 && i < sql.length) {
    if (sql.startsWith("/*", i) && sql[i + 2] !== "+") depth++;
    else if (sql.startsWith("*/", i)) depth--;
    else {
      i++;
      continue;
    }
    i += 2;
  }
  return i;
}

/** The text with everything that is not code blanked out: each place stays where it is. */
function codeOf(sql: string): string {
  let code = "";
  let next: RegExpExecArray | null;
  NOT_CODE.lastIndex = 0;
  while ((next = NOT_CODE.exec(sql))) {
    const block = next[0] === "/*";
    const end = block ? commentEnd(sql, next.index) : NOT_CODE.lastIndex;
    code += sql.slice(code.length, next.index);
    code += (block || next[0].startsWith("--") ? " " : "x").padEnd(end - next.index);
    NOT_CODE.lastIndex = end;
  }
  return code + sql.slice(code.length);
}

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

/** The code outside every parenthesis; one in parentheses is only `()`. */
function outer(code: string): string {
  let depth = 0;
  let out = "";
  for (const c of code) {
    if (c === ")") depth = Math.max(0, depth - 1);
    if (depth === 0) out += c;
    if (c === "(") depth++;
  }
  return out;
}

/** Whether a statement gives rows and writes nothing. Words such as `delete` are names too: only where a command can
 * stand are they read as one. */
export function givesRows(statement: string): boolean {
  const code = codeOf(statement).replace(/^[\s(]+/, "");
  if (!/^(select|with|values|from|table)\b/i.test(code)) return false;
  const top = outer(code);
  // `FROM t INSERT INTO …`, also after a WITH.
  if (/^(with|from)\b/i.test(code) && /\binsert\s+(into|overwrite)\b/i.test(top)) return false;
  // `WITH a AS (…), b AS (…) MERGE INTO …`: the command follows the last of the named queries.
  return !/^with\b((?!\b(select|values|from|table)\b)[\s\S])*\)\s*(insert|merge|update|delete)\b/i.test(top);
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
