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

const underWay = new Map<string, Promise<string | undefined>>();

/** Starts a sample, or joins the one of that table still being sent: the tab may close and open again meanwhile. */
export function sampleOnce(
  ws: string,
  text: string,
  start: () => Promise<string | undefined>,
): Promise<string | undefined> {
  const key = `${ws}\n${text}`;
  const sent = underWay.get(key) ?? start().finally(() => underWay.delete(key));
  underWay.set(key, sent);
  return sent;
}
