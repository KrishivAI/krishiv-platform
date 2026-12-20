// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Result values as text, apart from the editor's model so that a page that only shows results (a dashboard) does not
// load the editor's words.

export type Cell = unknown;

const NUMERIC = /^(tinyint|smallint|int|integer|bigint|long|short|byte|float|double|real|decimal|numeric)\b/i;

/** Numbers are right-aligned in the grid (wireframe sql-editor.html, `.num`). */
export function isNumeric(type: string): boolean {
  return NUMERIC.test(type.trim());
}

/**
 * A value as the grid shows it. Values arrive as JSON (HQ8): 64-bit integers, decimals, dates and times already
 * as the engine's strings, so nothing is re-rounded or shifted to the browser's zone; nested values as JSON text.
 * `null` is returned for SQL NULL so the grid can mark it apart from the string "null".
 */
export function cellText(value: Cell): string | null {
  if (value === null || value === undefined) return null;
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean" || typeof value === "bigint") return String(value);
  return JSON.stringify(value);
}
