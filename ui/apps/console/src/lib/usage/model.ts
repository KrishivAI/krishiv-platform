// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Usage page's rules: the period and the grouping that live in the address, the range each period asks for (in
// UTC, as the server's days are), and the rows of an answer in the order the page shows them.
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/usage.ts";

export type UsageBody = components["schemas"]["UsageBody"];
export type UsageGroup = components["schemas"]["Group"];

export const PERIODS = ["month", "last"] as const;
export type Period = (typeof PERIODS)[number];
export const GROUPS = ["person", "agent", "job", "compute", "team", "day"] as const;
/** A cost tag's key is declared by the organization, so it is not in `GROUPS`: `tag:cost_center`. */
export type GroupKey = (typeof GROUPS)[number] | `tag:${string}`;
export type View = { period: Period; by: GroupKey };

/** The figures of the CSV file. The last three come from compute hours, if those are kept. */
export const MEASURES = ["queries", "time", "cpu", "read", "compute", "core", "cost"] as const;
export type Measure = (typeof MEASURES)[number];

const DAY_MS = 86_400_000;
/** Compute hours are kept for this long; an older period has none (metering design). */
const HOURS_DAYS = 35;
const DEFAULTS: View = { period: "month", by: "person" };

export function parseGroup(text: string | null): GroupKey {
  if (text && /^tag:[a-z][a-z0-9_]{0,31}$/.test(text)) return text as GroupKey;
  return GROUPS.find((g) => g === text) ?? DEFAULTS.by;
}

/** The key of a grouping by cost tag, else undefined. */
export const tagOf = (by: GroupKey): string | undefined => (by.startsWith("tag:") ? by.slice(4) : undefined);

/** The address's view; a value this console does not know is the default. */
export function parseView(params: Pick<URLSearchParams, "get">): View {
  return {
    period: PERIODS.find((p) => p === params.get("period")) ?? DEFAULTS.period,
    by: parseGroup(params.get("by")),
  };
}

/** The address's query for `view`: only what differs from the defaults. */
export function viewSearch(view: View): string {
  const p = new URLSearchParams();
  if (view.period !== DEFAULTS.period) p.set("period", view.period);
  if (view.by !== DEFAULTS.by) p.set("by", view.by);
  const text = p.toString();
  return text ? `?${text}` : "";
}

/** The range a period asks for, `[from, to)`: months start on their first day at 00:00 UTC. */
export function rangeOf(period: Period, now: number): { from: string; to: string } {
  const at = new Date(now);
  const month = (offset: number) => Date.UTC(at.getUTCFullYear(), at.getUTCMonth() + offset, 1);
  const iso = (from: number, to: number) => ({ from: new Date(from).toISOString(), to: new Date(to).toISOString() });
  // In the month's first millisecond the range would be empty, which the server refuses.
  return period === "last" ? iso(month(-1), month(0)) : iso(month(0), Math.max(now, month(0) + 1));
}

/** Whether the server has no answer for `view`: teams and tags are known only from the hours it still keeps. */
export function tooOld(view: View, now: number): boolean {
  const { from } = rangeOf(view.period, now);
  return (view.by === "team" || tagOf(view.by) !== undefined) && Date.parse(from) < now - HOURS_DAYS * DAY_MS;
}

export function groupWord(by: GroupKey): string {
  const tag = tagOf(by);
  if (tag !== undefined) return m.byTag({ key: tag });
  switch (by) {
    case "agent":
      return m.byAgent();
    case "job":
      return m.byJob();
    case "compute":
      return m.byCompute();
    case "team":
      return m.byTeam();
    case "day":
      return m.byDay();
    default:
      return m.byPerson();
  }
}

/** `Nov 28, 2026`: a UTC day, or a moment's UTC day. */
export function dayText(at: string, locale?: string): string {
  return new Intl.DateTimeFormat(locale, { dateStyle: "medium", timeZone: "UTC" }).format(new Date(at));
}

/** `November`: the month that `at` is in, in UTC. */
export const monthText = (at: string, locale?: string): string =>
  new Intl.DateTimeFormat(locale, { month: "long", timeZone: "UTC" }).format(new Date(at));

/** Which of the figures that come from compute hours an answer has: a column without one value is left out. */
export function hourColumns(u: UsageBody): { compute: boolean; core: boolean; cost: boolean } {
  const any = (key: "compute_hours" | "core_hours" | "cost") =>
    u.totals[key] != null || u.groups.some((g) => g[key] != null);
  return { compute: any("compute_hours"), core: any("core_hours"), cost: any("cost") };
}

/** A row of the table. `id` shows under a name (or alone, when the answer has no name for it). `key` is unique in
 * a table: `kind:` and a kind for the rows that stand for no one value, `=` and the value for the others, so a tag
 * value that reads `kind:other` is still its own row. */
export type Row = { key: string; name: string; note: string; known: boolean; figures: UsageGroup };

/** The groups that stand for no one value of the key; undefined for any other. */
function specialRow(g: UsageGroup): Row | undefined {
  const row = (name: string, note: string): Row => ({ key: `kind:${g.kind}`, name, note, known: false, figures: g });
  switch (g.kind) {
    case "other":
      return row(m.rowOther(), m.rowOtherNote());
    case "idle":
      return row(m.rowIdle(), m.rowIdleNote());
    case "not_attributed":
      return row(m.rowNotAttributed(), m.rowNotAttributedNote());
    default:
      return undefined;
  }
}

function rowOf(g: UsageGroup, by: GroupKey, locale?: string): Row {
  const special = specialRow(g);
  if (special) return special;
  const row = (id: string | null | undefined, name: string | null | undefined, none: string, note = ""): Row => ({
    key: `=${id ?? ""}`,
    name: id == null ? none : name || id,
    note: id == null ? "" : note,
    known: id != null,
    figures: g,
  });
  if (tagOf(by) !== undefined) return row(g.tag, undefined, m.noneTag());
  switch (by) {
    case "agent":
      return row(g.agent, g.agent_name, m.noneAgent());
    case "job":
      return row(g.job, undefined, m.noneJob());
    case "compute":
      return row(g.compute, g.compute_name, m.noneCompute());
    case "team":
      return row(g.team, g.team_name ?? m.deletedTeam(), m.noneTeam(), g.team_name ? "" : (g.team ?? ""));
    case "day":
      return row(g.day, g.day ? dayText(g.day, locale) : undefined, "");
    default: {
      const kind = g.person_kind === "service" ? m.kindService() : g.person_kind === "agent" ? m.kindAgent() : "";
      // The engine records some failed statements under an id that is nobody's here: no name, so the id goes below.
      if (g.person != null && !g.person_name) return row(g.person, m.nonePerson(), "", g.person);
      return row(g.person, g.person_name, m.nonePerson(), kind);
    }
  }
}

/** The rows: days newest first, anything else by core hours, most first, then by queries and by name, so the order is
 * stable. Free time and the like come last. */
export function rowsOf(groups: readonly UsageGroup[], by: GroupKey, locale?: string): Row[] {
  const rows = groups.map((g) => rowOf(g, by, locale));
  if (by === "day") return rows.sort((a, b) => b.key.localeCompare(a.key));
  const last = (r: Row) => Number(special(r));
  const hours = (r: Row) => r.figures.core_hours ?? -1;
  return rows.sort(
    (a, b) =>
      last(a) - last(b) || hours(b) - hours(a) || b.figures.queries - a.figures.queries || a.name.localeCompare(b.name),
  );
}

/** Whether a row stands for no one value: other values, free time, use that belongs to nobody. */
export const special = (r: Row): boolean => r.figures.kind !== "value";

/** A group's figure; null when the answer has none, which is not the same as 0. */
export function figureOf(g: UsageGroup, measure: Measure): number | null {
  switch (measure) {
    case "queries":
      return g.queries;
    case "time":
      return g.wall_ns;
    case "cpu":
      return g.cpu_ns;
    case "read":
      return g.bytes_scanned;
    case "compute":
      return g.compute_hours ?? null;
    case "core":
      return g.core_hours ?? null;
    default:
      return g.cost ?? null;
  }
}

/** The measures an answer has figures for. */
export function measuresOf(u: UsageBody): Measure[] {
  const has = hourColumns(u);
  return MEASURES.filter((x) => (x === "compute" || x === "core" || x === "cost" ? has[x] : true));
}

export function measureWord(measure: Measure): string {
  switch (measure) {
    case "queries":
      return m.queries();
    case "time":
      return m.time();
    case "cpu":
      return m.cpuTime();
    case "read":
      return m.dataRead();
    case "compute":
      return m.computeHours();
    case "core":
      return m.coreHours();
    default:
      return m.cost();
  }
}
