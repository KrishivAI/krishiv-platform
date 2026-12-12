// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The Advisor tab's rows (admin.v1 revision 5): the engine console's Advisor page read through the platform. Per
// table, the partition column its finished queries filter on that would skip the most data, then the other
// candidates. Pure functions, unit-tested.
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/computes.ts";

export type TableAdvice = components["schemas"]["TableAdvice"];
export type AdvisedColumn = components["schemas"]["AdvisedColumn"];

/** The tables whose name holds the filter, case ignored; an empty filter keeps them all. */
export function filterTables(tables: readonly TableAdvice[], filter: string): TableAdvice[] {
  const f = filter.trim().toLowerCase();
  return f ? tables.filter((t) => t.table_name.toLowerCase().includes(f)) : [...tables];
}

/** A table's best suggestion (rank 1) and the rest, by rank whatever order the answer used. */
export function ranked(t: TableAdvice): { best: AdvisedColumn | undefined; others: AdvisedColumn[] } {
  const byRank = [...t.columns].sort((a, b) => a.rank - b.rank);
  return { best: byRank[0], others: byRank.slice(1) };
}

/** `42%` of a fraction 0..1, whole percent above 1 %, one decimal below it, `<0.1%` for a tiny non-zero share. */
export function share(fraction: number, locale?: string): string {
  if (fraction > 0 && fraction < 0.001) return m.shareTiny();
  const digits = fraction < 0.01 ? 1 : 0;
  return new Intl.NumberFormat(locale, { style: "percent", maximumFractionDigits: digits }).format(fraction);
}
