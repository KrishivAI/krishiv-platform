// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the Data page says about a table: how many rows, when its data last changed, who uses it and who may read it.
import type { components } from "#lib/api/schema.gen.ts";
import { rowCount, type StatsItem } from "#lib/catalog/tablestats.ts";
import * as m from "#lib/i18n/gen/data-table.ts";
import { timeZone } from "#lib/i18n/runtime.svelte.ts";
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
  const zone = { timeZone: timeZone() };
  const yearOf = (at: number) => new Intl.DateTimeFormat("en", { ...zone, year: "numeric" }).format(at);
  const year = yearOf(t) === yearOf(now) ? {} : { year: "numeric" as const };
  return new Intl.DateTimeFormat(locale, { ...zone, day: "numeric", month: "long", ...year }).format(t);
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

/** As many names as are read at a glance, each once, then how many more there are. `open`: the server has more names than
 *  these, so their number is not known. */
export function namesText(names: readonly string[], most = 5, open = false): string {
  const each = [...new Set(names)];
  if (open && each.length > 0) return m.othersOpen({ names: each.slice(0, most).join(", ") });
  const more = each.length - most;
  return more > 0 ? m.others({ names: each.slice(0, most).join(", "), count: more }) : each.join(", ");
}

const idOf = (p: { kind: string; id: string }): string => `${p.kind}/${p.id}`;

/** The verbs that let somebody read what is in a table. */
const READS: ReadonlySet<string> = new Set(["READ", "MANAGE"]);

/** The owner, then everybody a grant lets read. One who may not use the schema or catalog above cannot use the grant. */
export function readers(of: Pick<components["schemas"]["ObjectGrants"], "items" | "owner" | "warnings">): string[] {
  const shut = new Set(of.warnings.filter((w) => w.code === "parent_not_visible").map((w) => idOf(w.grantee)));
  const who = [
    ...(of.owner ? [of.owner] : []),
    ...of.items.filter((g) => READS.has(g.verb.toUpperCase()) && !shut.has(idOf(g.grantee))).map((g) => g.grantee),
  ];
  return [...new Set(who.map((p) => p.name || p.id))];
}

/** The catalogs that every workspace has beside its own one. */
export const BUILT_IN: ReadonlySet<string> = new Set(["users", "admin", "system"]);
/** The schema that a new workspace starts with. */
export const SHARED = "shared";
/** The volume that every person's own schema starts with. */
const OWN_FILES = "files";
/** How many volumes, functions and the like somebody made in a schema: nothing that is there from the start. */
export function othersIn(
  schema: { name: string; personal_of?: string | null },
  items: readonly { kind: string; name: string }[],
): number {
  if (schema.name.startsWith("__")) return 0;
  const given = (o: { kind: string; name: string }) =>
    !!schema.personal_of && o.kind === "volume" && o.name.toLowerCase() === OWN_FILES;
  return items.filter((o) => !READ_AS_TABLE.has(o.kind) && !given(o)).length;
}
/** Whether somebody made this schema: not a person's own, not the one a workspace starts with, not a hidden one. */
export const madeBySomebody = (s: { name: string; personal_of?: string | null }): boolean =>
  !s.personal_of && s.name !== SHARED && !s.name.startsWith("__");
