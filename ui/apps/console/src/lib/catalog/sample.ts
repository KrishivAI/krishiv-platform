// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Sample tab's text and how it shows a value (T13 U1.2). No DOM, no calls, none of the SQL editor's messages.
import { qualified } from "./names.ts";

/** Rows a sample reads: the first 100, as the catalog spec's object page says. */
export const SAMPLE_ROWS = 100;

/** `SELECT * FROM main.sales.\`daily totals\` LIMIT 100`: each part quoted as needed. */
export function sampleText(parts: readonly string[]): string {
  return `SELECT * FROM ${qualified(...parts)} LIMIT ${SAMPLE_ROWS}`;
}

/**
 * A value as the grid shows it: the engine's strings as they come (64-bit integers, decimals, dates), nested values
 * as JSON text, and `null` for SQL NULL so the grid marks it apart from the string "null".
 */
export function cellText(value: unknown): string | null {
  if (value === null || value === undefined) return null;
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean" || typeof value === "bigint") return String(value);
  return JSON.stringify(value);
}
