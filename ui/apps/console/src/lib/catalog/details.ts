// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Details tab's lines, read from an object's untyped `details` (each kind has its own fields).

/** One line: the field as the catalog API names it, its value as text. */
export type DetailRow = { key: string; value: string };

/** Fields shown first, in this order; any other field follows by name. */
const DETAIL_ORDER = ["format", "managed", "location", "stored_bytes", "size_bytes", "snapshots", "time_travel_days"];

/**
 * Known fields first, then the rest by name; a byte count through `bytes`, a yes or no through `yesNo`, a nested
 * value as JSON, an absent or null value left out.
 */
export function detailRows(
  details: Record<string, unknown>,
  bytes: (n: number) => string,
  yesNo: (v: boolean) => string,
): DetailRow[] {
  const rank = (k: string) => {
    const at = DETAIL_ORDER.indexOf(k);
    return at < 0 ? DETAIL_ORDER.length : at;
  };
  const written = (key: string, v: unknown): string => {
    if (typeof v === "number" && key.endsWith("_bytes")) return bytes(v);
    if (typeof v === "boolean") return yesNo(v);
    return typeof v === "object" ? JSON.stringify(v) : String(v);
  };
  return Object.entries(details)
    .filter(([, v]) => v !== null && v !== undefined)
    .sort(([a], [b]) => rank(a) - rank(b) || a.localeCompare(b))
    .map(([key, v]) => ({ key, value: written(key, v) }));
}
