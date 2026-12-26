// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A list that reads itself again never moves the row under the pointer: rows that arrive above the ones already shown
// wait behind "3 new" until the person asks for them.

export type Keyed = { key: string };

/** What to show of `rows`, and the new ones that would push a known row down. Rows after the last known one (a further
 *  page) push nothing, and a list that showed nothing yet has nothing to move. */
export function splitNew<T extends Keyed>(
  rows: readonly T[],
  known: ReadonlySet<string>,
): { shown: T[]; waiting: T[] } {
  const last = rows.findLastIndex((r) => known.has(r.key));
  const waits = (r: T, i: number) => i < last && !known.has(r.key);
  return { shown: rows.filter((r, i) => !waits(r, i)), waiting: rows.filter(waits) };
}

export const NO_KEYS: ReadonlySet<string> = new Set();

/** `keys` and those of `rows`; the same set when it holds them all. */
export function withKeys(keys: ReadonlySet<string>, rows: readonly Keyed[]): ReadonlySet<string> {
  return rows.every((r) => keys.has(r.key)) ? keys : new Set([...keys, ...rows.map((r) => r.key)]);
}
