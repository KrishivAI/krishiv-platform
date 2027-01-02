// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The text of a query in coloured parts, for reading only: the editor's own highlighter is a large download for a few
// lines. Quotes and comments go by Spark's rules; a word is coloured when it is a keyword or stands before "(".

export type SqlPart = { text: string; kind?: "word" | "text" | "number" | "comment" };

const KEYWORDS: ReadonlySet<string> = new Set(
  (
    "add all alter analyze and anti any as asc between by cache cascade case cast cluster column columns comment create " +
    "cross cube current database date delete desc describe distinct distribute drop else end escape except exists " +
    "explain external extract false filter first following for from full function grant group grouping having if ilike " +
    "in inner insert intersect interval into is join last lateral left like limit location matched merge minus " +
    "natural not null nulls offset on or order outer over overwrite partition partitioned pivot preceding properties " +
    "qualify range recursive refresh rename replace revoke right rlike rollup row rows schema select semi set sets show " +
    "sort table tablesample temporary then timestamp to true truncate unbounded union unpivot update use using values " +
    "view when where window with"
  ).split(" "),
);

const PIECE =
  /(--[^\n]*|\/\*[^]*?(?:\*\/|$))|('(?:\\[^]|[^'\\])*(?:'|$)|"(?:\\[^]|[^"\\])*(?:"|$))|(`(?:``|[^`])*(?:`|$))|((?<![\p{L}\p{N}_])\d+(?:\.\d+)?(?:e[+-]?\d+)?(?![\p{L}\p{N}_]))|([\p{L}_][\p{L}\p{N}_]*)/giu;

/** The parts of `sql` in order; together they are the text itself. */
export function sqlParts(sql: string): SqlPart[] {
  const parts: SqlPart[] = [];
  let plain = "";
  let end = 0;
  const put = (text: string, kind: SqlPart["kind"]) => {
    if (!kind) return void (plain += text);
    if (plain) parts.push({ text: plain });
    plain = "";
    parts.push({ text, kind });
  };
  for (const found of sql.matchAll(PIECE)) {
    const [text, comment, quoted, , number, word] = found;
    put(sql.slice(end, found.index), undefined);
    end = found.index + text.length;
    // `t.date` is a column, whatever its name.
    const isWord =
      word !== undefined && sql[found.index - 1] !== "." && (KEYWORDS.has(word.toLowerCase()) || sql[end] === "(");
    put(text, comment ? "comment" : quoted ? "text" : number ? "number" : isWord ? "word" : undefined);
  }
  put(sql.slice(end), undefined);
  if (plain) parts.push({ text: plain });
  return parts;
}
