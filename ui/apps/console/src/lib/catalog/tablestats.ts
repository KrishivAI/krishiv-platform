// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A table's statistics trend as the History tab shows it: when the data last changed, how many rows there are, and the
// row count after each commit. The numbers come from the commits' own summaries, so any of them can be missing.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { catalogKeys as keys } from "#lib/catalog/keys.ts";
import type { ChartData } from "#lib/dashboards/rows.ts";

export type StatsItem = components["schemas"]["StatsItem"];
type StatsPage = components["schemas"]["TableStats"];

export const statsQuery = (ws: string, id: string) => ({
  queryKey: keys.stats(ws, id),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: StatsPage) => last.next_page_token ?? undefined,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/tables/{id}/stats", {
        params: { path: { ws, id }, query: { page_size: 50, page_token: pageParam } },
      }),
    ),
});

export type RowCount = { rows: number } | { unknown: "missing" | "deletes" | "inconsistent" };

/**
 * The rows a reader sees after a commit. `total_records` counts the rows in the data files, so it is the answer only
 * without delete files. With them the count depends on the table's format version, which the answer does not carry:
 * unknown, never a number that may be wrong.
 */
export function rowCount(s: StatsItem): RowCount {
  if (s.inconsistent) return { unknown: "inconsistent" };
  const deletes = [s.total_position_deletes, s.total_equality_deletes];
  if (deletes.some((n) => (n ?? 0) > 0)) return { unknown: "deletes" };
  if (s.total_records == null || s.total_records < 0 || deletes.some((n) => n == null)) return { unknown: "missing" };
  return { rows: s.total_records };
}

const DATA = new Set(["append", "overwrite", "delete"]);

/**
 * Whether a commit counts as a data change, by the server's rule for loads: an append, overwrite or delete does, and
 * so does publishing a branch (`forward`). A compaction does not, nor does a rollback: it changes the rows a reader
 * sees, but brings back older data.
 */
export const bringsData = (s: StatsItem): boolean =>
  s.moved == null ? DATA.has(s.operation ?? "") : s.moved === "forward";

/** An instant as milliseconds of the wall clock in `timeZone`, which is what the chart's axis prints. */
export function wallClock(iso: string, timeZone?: string): number {
  const parts = new Intl.DateTimeFormat("en-US", {
    timeZone,
    hourCycle: "h23",
    year: "numeric",
    month: "numeric",
    day: "numeric",
    hour: "numeric",
    minute: "numeric",
    second: "numeric",
  }).formatToParts(new Date(iso));
  const n = (type: Intl.DateTimeFormatPartTypes) => Number(parts.find((p) => p.type === type)?.value);
  return Date.UTC(n("year"), n("month") - 1, n("day"), n("hour"), n("minute"), n("second"));
}

/** The row count after each commit, oldest first; an unknown count is a gap. `items` come newest first. */
export function rowsChart(items: readonly StatsItem[], name: string, timeZone?: string): ChartData {
  const sorted = items.toReversed();
  const at: number[] = [];
  // The hour that repeats when the clocks go back must not draw the line backwards.
  for (const s of sorted) at.push(Math.max(wallClock(s.committed_at, timeZone), at.at(-1) ?? -Infinity));
  const values = sorted.map((s) => {
    const count = rowCount(s);
    return "rows" in count ? count.rows : null;
  });
  return {
    axis: "time",
    clock: true,
    at,
    names: sorted.map((s) => s.committed_at),
    series: [{ name, values }],
    hidden: 0,
  };
}
