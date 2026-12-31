// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Sample tab's text. No DOM, no calls, none of the SQL editor's messages.
import { qualified } from "./names.ts";

/** Rows a sample reads: the first 100, as the catalog spec's object page says. */
export const SAMPLE_ROWS = 100;

/** `SELECT * FROM main.sales.\`daily totals\` LIMIT 100`: each part quoted as needed. */
export function sampleText(parts: readonly string[]): string {
  return `SELECT * FROM ${qualified(...parts)} LIMIT ${SAMPLE_ROWS}`;
}
