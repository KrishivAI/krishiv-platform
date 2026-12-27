// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Usage page's rules: the period and the grouping that live in the address, the range each period asks for (in
// UTC, as the server's days are), and the rows of an answer in the order the page shows them.
import type { components } from "#lib/api/schema.gen.ts";
import { BYTE_UNITS, dataBytes, durationText } from "#lib/format.ts";
import * as m from "#lib/i18n/gen/usage.ts";
import { currencyDecimals, moneyText } from "#lib/money.ts";

export type UsageBody = components["schemas"]["UsageBody"];
export type UsageGroup = components["schemas"]["Group"];

export const PERIODS = ["7d", "30d", "month", "last"] as const;
export type Period = (typeof PERIODS)[number];
export const GROUPS = ["person", "agent", "job", "compute", "team", "day"] as const;
/** A cost tag's key is declared by the organization, so it is not in `GROUPS`: `tag:cost_center`. */
export type GroupKey = (typeof GROUPS)[number] | `tag:${string}`;
export type View = { period: Period; by: GroupKey };

/** The figures the page can show per day and on a phone. The last three come from compute hours, if those are kept. */
export const MEASURES = ["queries", "time", "cpu", "read", "compute", "core", "cost"] as const;
export type Measure = (typeof MEASURES)[number];

const DAY_MS = 86_400_000;
/** Compute hours are kept for this long; an older period has none (metering design). */
const HOURS_DAYS = 35;
const DEFAULTS: View = { period: "30d", by: "person" };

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

/** The address's query for `view` and a chosen measure: only what differs from the defaults. */
export function viewSearch(view: View, measure?: Measure): string {
  const p = new URLSearchParams();
  if (view.period !== DEFAULTS.period) p.set("period", view.period);
  if (view.by !== DEFAULTS.by) p.set("by", view.by);
  if (measure) p.set("measure", measure);
  const text = p.toString();
  return text ? `?${text}` : "";
}

/** The range a period asks for, `[from, to)`: months start on their first day at 00:00 UTC. */
export function rangeOf(period: Period, now: number): { from: string; to: string } {
  const at = new Date(now);
  const month = (offset: number) => Date.UTC(at.getUTCFullYear(), at.getUTCMonth() + offset, 1);
  const iso = (from: number, to: number) => ({ from: new Date(from).toISOString(), to: new Date(to).toISOString() });
  switch (period) {
    case "7d":
      return iso(now - 7 * DAY_MS, now);
    case "month":
      // In the month's first millisecond the range would be empty, which the server refuses.
      return iso(month(0), Math.max(now, month(0) + 1));
    case "last":
      return iso(month(-1), month(0));
    default:
      return iso(now - 30 * DAY_MS, now);
  }
}

/** Whether the server has no answer for `view`: teams and tags are known only from the hours it still keeps. */
export function tooOld(view: View, now: number): boolean {
  const { from } = rangeOf(view.period, now);
  return (view.by === "team" || tagOf(view.by) !== undefined) && Date.parse(from) < now - HOURS_DAYS * DAY_MS;
}

export function periodWord(period: Period): string {
  switch (period) {
    case "7d":
      return m.period7d();
    case "month":
      return m.periodMonth();
    case "last":
      return m.periodLast();
    default:
      return m.period30d();
  }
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

/** The range's days as a person reads them: the end is exclusive, so a range to midnight ends the day before. */
export function rangeText(from: string, to: string, locale?: string): string {
  const last = new Date(Date.parse(to) - 1).toISOString();
  return m.rangeLine({ from: dayText(from, locale), to: dayText(last, locale) });
}

/** A sum of times: `3 h 5 min` from an hour on, else as one query's duration. */
export function timeText(ns: number, locale?: string): string {
  const ms = ns / 1e6;
  const minutes = Math.round(ms / 60_000);
  if (minutes < 60) return durationText(ms, locale);
  const hours = new Intl.NumberFormat(locale).format(Math.floor(minutes / 60));
  return m.hours({ hours, minutes: minutes % 60 });
}

/** Which of the figures that come from compute hours an answer has: a column without one value is left out. */
export function hourColumns(u: UsageBody): { compute: boolean; core: boolean; cost: boolean } {
  const any = (key: "compute_hours" | "core_hours" | "cost") =>
    u.totals[key] != null || u.groups.some((g) => g[key] != null);
  // With no currency there is no cost to show.
  return { compute: any("compute_hours"), core: any("core_hours"), cost: u.currency != null && any("cost") };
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
      return row(g.person, g.person_name, m.nonePerson(), kind);
    }
  }
}

/** The rows: days newest first. Anything else by queries, most first, and teams and tags by core hours before that,
 * as they are there for the cost; then by name, so the order is stable. Free time and the like come last. */
export function rowsOf(groups: readonly UsageGroup[], by: GroupKey, locale?: string): Row[] {
  const rows = groups.map((g) => rowOf(g, by, locale));
  if (by === "day") return rows.sort((a, b) => b.key.localeCompare(a.key));
  const byHours = by === "team" || tagOf(by) !== undefined;
  const last = (r: Row) => Number(specialRow(r.figures) !== undefined);
  const hours = (r: Row) => (byHours ? (r.figures.core_hours ?? -Infinity) : 0);
  return rows.sort(
    (a, b) =>
      last(a) - last(b) ||
      (hours(a) === hours(b) ? 0 : hours(b) - hours(a)) ||
      b.figures.queries - a.figures.queries ||
      a.name.localeCompare(b.name),
  );
}

/** The address's measure; undefined when it names none that this console knows. */
export const parseMeasure = (text: string | null): Measure | undefined => MEASURES.find((x) => x === text);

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

/** The measure to show: the chosen one if the answer has it, else core hours, else queries. */
export function measureOf(chosen: Measure | undefined, u: UsageBody): Measure {
  const all = measuresOf(u);
  if (chosen && all.includes(chosen)) return chosen;
  return all.includes("core") ? "core" : "queries";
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

/** A figure in full, as the totals and the table show it. */
export function measureText(value: number, measure: Measure, locale?: string, currency?: string | null): string {
  switch (measure) {
    case "time":
    case "cpu":
      return timeText(value, locale);
    case "read":
      return dataBytes(value, locale);
    case "compute":
    case "core":
      return new Intl.NumberFormat(locale, { maximumFractionDigits: 2 }).format(value);
    case "cost":
      return currency ? moneyText(value, currency, locale) : new Intl.NumberFormat(locale).format(value);
    default:
      return new Intl.NumberFormat(locale).format(value);
  }
}

export type Day = { day: string; value: number | null };

/** One figure for every UTC day of an answer grouped by day, oldest first. A day the answer leaves out had no use, so
 * it is 0; a day it has without this figure stays null: not known. */
export function daysOf(u: UsageBody, measure: Measure): Day[] {
  const known = new Map<string, number | null>();
  for (const g of u.groups) if (g.kind === "value" && g.day) known.set(g.day.slice(0, 10), figureOf(g, measure));
  const days: Day[] = [];
  const end = Date.parse(u.to);
  for (let at = Math.floor(Date.parse(u.from) / DAY_MS) * DAY_MS; at < end; at += DAY_MS) {
    const day = new Date(at).toISOString().slice(0, 10);
    days.push({ day, value: known.has(day) ? (known.get(day) ?? null) : 0 });
  }
  return days;
}

/** What the chart's axis counts in, so its numbers stay short: `per` of the measure's own unit make one. */
export function chartUnit(measure: Measure, max: number, currency?: string | null): { per: number; unit: string } {
  if (measure === "cost" && currency) return { per: 10 ** currencyDecimals(currency), unit: "" };
  if (measure === "time" || measure === "cpu") {
    if (max >= 3.6e12) return { per: 3.6e12, unit: m.unitHours() };
    if (max >= 6e10) return { per: 6e10, unit: m.unitMinutes() };
    return { per: 1e9, unit: m.unitSeconds() };
  }
  if (measure === "read") {
    let step = 0;
    while (max >= 1024 ** (step + 1) && step < BYTE_UNITS.length - 1) step++;
    return { per: 1024 ** step, unit: BYTE_UNITS[step] ?? "" };
  }
  return { per: 1, unit: "" };
}

/** A day as short as an axis needs it: `28 Nov`. */
export const dayShort = (day: string, locale?: string): string =>
  new Intl.DateTimeFormat(locale, { day: "numeric", month: "short", timeZone: "UTC" }).format(new Date(day));

/** A column from the baseline up to `top`, its upper corners rounded, its foot square. */
export function columnPath(x: number, base: number, top: number, thick: number): string {
  const r = Math.max(0, Math.min(4, base - top, thick / 2));
  const [a, b] = [x - thick / 2, x + thick / 2];
  return `M${a},${base}V${top + r}Q${a},${top} ${a + r},${top}H${b - r}Q${b},${top} ${b},${top + r}V${base}Z`;
}
