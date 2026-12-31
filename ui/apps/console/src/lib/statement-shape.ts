// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A statement as the query history can be compared with it. The history masks what it keeps: comments go, each string
// and number becomes `?`, and one space stands between any two parts. The same is done here to both texts, and a
// masked text stays as it is.
import { BLOCK_COMMENT } from "./sql-comment.ts";

/** What is masked, dropped or passed over, as the engine's lexer splits a text. Names in backticks and words are here
 * so that nothing within them is taken for a string or a number. */
const PARTS = new RegExp(
  [
    String.raw`(?<comment>--[^\n]*|${BLOCK_COMMENT})`,
    // `r'…'` has no escapes; a string that does not end goes to the end of the text.
    String.raw`(?<value>r'[^']*(?:'|$)|r"[^"]*(?:"|$)` +
      String.raw`|'[^'\\]*(?:\\[^][^'\\]*)*(?:'|\\?$)|"[^"\\]*(?:\\[^][^"\\]*)*(?:"|\\?$)` +
      String.raw`|\$(?<tag>\p{L}*)\$[^]*?(?:\$\k<tag>\$|$)` +
      String.raw`|(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?(?:bd|[dflsy])?(?![\p{L}\p{N}_]))`,
    "`[^`]*(?:`|$)",
    String.raw`[\p{L}\p{N}_]+`,
  ].join("|"),
  "giu",
);

/** The text without comments, white space and values. Strings side by side (`'it''s'`) are one. */
export function shapeOf(sql: string): string {
  return sql
    .replace(PARTS, (part: string, comment?: string, value?: string) =>
      comment !== undefined ? " " : value !== undefined ? "?" : part,
    )
    .replace(/\s+/g, "")
    .replace(/\?+/g, "?");
}

/** The history cuts a masked text at 4096 bytes: one nearly that long may be the start of a longer one. */
const CUT = 4_000;

/** Whether a text of the history is one of these statements, by their shapes. */
export function isOneOf(text: string, shapes: ReadonlySet<string>): boolean {
  if (shapes.size === 0) return false;
  const shape = shapeOf(text);
  if (shapes.has(shape)) return true;
  return new TextEncoder().encode(text).length >= CUT && [...shapes].some((whole) => whole.startsWith(shape));
}
