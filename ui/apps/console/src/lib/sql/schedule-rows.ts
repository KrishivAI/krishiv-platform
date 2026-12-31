// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What a scheduled query does with its rows. A job keeps no rows of its own, so the query's last statement is written
// around: its rows replace a table's, are added to them, or fail the run. The engine writes only to a table that exists
// (it creates none in a catalog of the platform), and puts each column where its name is.

export const ROWS = ["replace", "add", "check"] as const;
export type Rows = (typeof ROWS)[number];

/** Comments and quoted text, in one pattern so that a `;` or a quote inside one starts nothing. Of a block comment only
 * its start: they nest, which no pattern can follow. What a hint holds is read as code: only its two marks are here. */
const NOT_CODE =
  /--(?:\\\n|[^\r\n])*|\/\*\+|\*\/|\/\*|\b[rR](?:'[^']*'|"[^"]*")|'(?:\\[\s\S]|[^'\\])*'|"(?:\\[\s\S]|[^"\\])*"|`[^`]*`|\$([A-Za-z]*)\$[\s\S]*?\$\1\$/g;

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

/** The text with everything that is not code blanked out: each place stays where it is. `hintEnd` stands where a hint
 * ends. */
export function codeOf(sql: string, hintEnd = " "): string {
  let code = "";
  let next: RegExpExecArray | null;
  NOT_CODE.lastIndex = 0;
  while ((next = NOT_CODE.exec(sql))) {
    const block = next[0] === "/*";
    const end = block ? commentEnd(sql, next.index) : NOT_CODE.lastIndex;
    code += sql.slice(code.length, next.index);
    code += (next[0] === "*/" ? hintEnd : /^(--|\/\*)/.test(next[0]) ? " " : "x").padEnd(end - next.index);
    NOT_CODE.lastIndex = end;
  }
  return code + sql.slice(code.length);
}

/** After these a statement of a script starts. */
const STARTS = new Set(["", ";", ":", "then", "else", "do", "loop", "repeat", "begin"]);
/** `END IF` and the like end another block than `BEGIN`. */
const OTHER_ENDS = new Set(["if", "case", "while", "loop", "repeat", "for"]);
/** After these a value stands, so an `end` there is a name: `CASE WHEN x THEN end END`. */
const VALUE_NEXT = /^(?:[^\w)\]}]|case|when|then|else|and|or|not|like|between)$/;

/** The statements of a text, without their semicolons. A script (`BEGIN … END`) is one, wherever it stands. */
export function statementsIn(sql: string): string[] {
  const code = codeOf(sql);
  const found: string[] = [];
  let from = 0;
  const take = (to: number) => {
    if (code.slice(from, to).trim() !== "") found.push(sql.slice(from, to).trim());
    from = to + 1;
  };
  const words = [...code.matchAll(/\w+|[^\w\s]/g)].map((w) => ({ at: w.index, word: w[0].toLowerCase() }));
  let depth = 0;
  // The open `CASE … END` of an expression. A `CASE` that starts a statement ends in `END CASE` and is not one.
  let cases = 0;
  let last = "";
  // `DECLARE … HANDLER FOR … BEGIN`: the block of a handler follows its condition.
  let handler = false;
  words.forEach(({ at, word }, i) => {
    const next = words[i + 1]?.word ?? "";
    if (word === ";") {
      if (depth === 0) take(at);
      handler = false;
      cases = 0;
    } else if (word === "case") {
      if (cases > 0 || !STARTS.has(last)) cases++;
    } else if (word === "end" && cases > 0) {
      if (!VALUE_NEXT.test(last)) cases--;
    } else if (word === "handler" && depth > 0) handler = true;
    else if (word === "begin") {
      // Outside a script only the start of a statement, after its label if it has one. In an expression it is a name.
      const starts = depth > 0 ? STARTS.has(last) || handler : /^\s*(?:\w+\s*:\s*)?$/.test(code.slice(from, at));
      if (starts && cases === 0) {
        depth++;
        handler = false;
      }
    } else if (word === "end" && depth > 0 && (last === ";" || last === "begin") && !OTHER_ENDS.has(next)) depth--;
    last = word;
  });
  take(code.length);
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

/** The code after a statement's named queries: `WITH a AS (…), b (x) AS (…) MERGE INTO …` goes on after the first `)`
 * that neither another one nor the query of a list of columns follows. */
const AFTER_WITH = /^with\b[\s\S]*?\(\)\s*(?!,|as\b|max\s+recursion\b|\()(\S[\s\S]*)/i;

/** `FROM t INSERT INTO …`: the command follows the tables. After a SELECT, a comma or a JOIN the word is a name. */
const FROM_INSERT = /^from\b(?:(?!\bselect\b)[\s\S])*(?<!(?:,|\bfrom|\bjoin|\bas)\s*)\binsert\s+(?:into|overwrite)\b/i;

/** Whether a statement gives rows and writes nothing. Words such as `delete` are names too: only where a command can
 * stand are they read as one. */
export function givesRows(statement: string): boolean {
  const code = codeOf(statement).replace(/^[\s(]+/, "");
  if (!/^(select|with|values|from|table)\b/i.test(code)) return false;
  const top = outer(code);
  const main = /^with\b/i.test(top) ? (AFTER_WITH.exec(top)?.[1] ?? "") : top;
  return !/^(insert|merge|update|delete)\b/i.test(main) && !FROM_INSERT.test(main);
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
