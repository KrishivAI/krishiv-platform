// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A block comment of SQL as a pattern, for the few places that pass over one without a whole lexer.

/**
 * As the engine reads one: a comment may hold others, a hint (`/*+`) starts none, and one without an end goes to the end
 * of the text. A pattern cannot count, so it knows comments six deep.
 */
export const BLOCK_COMMENT = Array.from({ length: 5 }).reduce<string>(
  (inner) => String.raw`/\*(?!\+)(?:[^*/]+|\*(?!/)|/(?!\*(?!\+))|${inner})*(?:\*/|$)`,
  String.raw`/\*(?!\+)[^]*?(?:\*/|$)`,
);
