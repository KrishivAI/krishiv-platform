// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the Data page says about a table: how many rows, when its data last changed, who uses it and who may read it.
import type { components } from "#lib/api/schema.gen.ts";
import { rowCount, type StatsItem } from "#lib/catalog/tablestats.ts";
import * as m from "#lib/i18n/gen/data-table.ts";
import { atText, daysFrom } from "#lib/jobs/when.ts";

/** The kinds that are read as a table is. */
export const READ_AS_TABLE: ReadonlySet<string> = new Set([
  "table",
  "view",
  "metric_view",
  "materialized_view",
  "streaming_table",
]);

/** "4.1 million", and every digit below a million. */
export function amountText(n: number, locale?: string): string {
  return new Intl.NumberFormat(
    locale,
    n < 1_000_000 ? {} : { notation: "compact", compactDisplay: "long", maximumFractionDigits: 1 },
  ).format(n);
}

/** "1 row", "1,204 rows", "4.1 million rows". */
export const rowsText = (n: number, locale?: string): string =>
  n < 1_000_000 ? m.rows({ count: n }) : m.rowsAbout({ n: amountText(n, locale) });

/** "today at 05:40"; from two days on the day alone. */
export function updatedText(iso: string, now: number, locale?: string): string {
  const t = Date.parse(iso);
  if (!Number.isFinite(t)) return "";
  if (Math.abs(daysFrom(now, t)) < 2) return atText(iso, now, locale);
  const year = new Date(t).getFullYear() === new Date(now).getFullYear() ? undefined : ("numeric" as const);
  return new Intl.DateTimeFormat(locale, { day: "numeric", month: "long", ...(year ? { year } : {}) }).format(t);
}

const DATA = new Set(["append", "overwrite", "delete"]);

/**
 * Whether a commit counts as a data change, by the server's rule for loads: an append, overwrite or delete does, and
 * so does publishing a branch (`forward`). A compaction does not, nor does a rollback: it changes the rows a reader
 * sees, but brings back older data.
 */
const bringsData = (s: StatsItem): boolean => (s.moved == null ? DATA.has(s.operation ?? "") : s.moved === "forward");

/** The rows now and the last change of the data, from a table's commits, newest first. Either may not be known. */
export function stateOf(commits: readonly StatsItem[]): { rows?: number; at?: string } {
  const [last] = commits;
  const count = last && rowCount(last);
  const at = commits.find(bringsData)?.committed_at;
  return { ...(count && "rows" in count ? { rows: count.rows } : {}), ...(at ? { at } : {}) };
}

/** The line under a table's name; nothing where the commits say nothing. */
export function tableLine(commits: readonly StatsItem[], now: number, locale?: string): string | undefined {
  const { rows, at } = stateOf(commits);
  const amount = rows === undefined ? undefined : rowsText(rows, locale);
  const when = at === undefined ? "" : updatedText(at, now, locale);
  if (amount && when) return m.rowsUpdated({ rows: amount, when });
  return amount ?? (when ? m.updated({ when }) : undefined);
}

/** As many names as are read at a glance, each once, then how many more there are. */
export function namesText(names: readonly string[], most = 5): string {
  const each = [...new Set(names)];
  const more = each.length - most;
  return more > 0 ? m.others({ names: each.slice(0, most).join(", "), count: more }) : each.join(", ");
}

/** The verbs that let somebody read what is in a table. */
const READS: ReadonlySet<string> = new Set(["READ", "MANAGE"]);

/** The owner, then everybody a grant lets read. */
export function readers(of: Pick<components["schemas"]["ObjectGrants"], "items" | "owner">): string[] {
  const who = [
    ...(of.owner ? [of.owner] : []),
    ...of.items.filter((g) => READS.has(g.verb.toUpperCase())).map((g) => g.grantee),
  ];
  return [...new Set(who.map((p) => p.name || p.id))];
}
