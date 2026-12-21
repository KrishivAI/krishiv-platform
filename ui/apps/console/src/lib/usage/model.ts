// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Usage page's rules: the period and the grouping that live in the address, the range each period asks for (in
// UTC, as the server's days are), and the rows of an answer in the order the page shows them.
import type { components } from "#lib/api/schema.gen.ts";
import { durationText } from "#lib/format.ts";
import * as m from "#lib/i18n/gen/usage.ts";

export type UsageBody = components["schemas"]["UsageBody"];
export type UsageGroup = components["schemas"]["Group"];

export const PERIODS = ["7d", "30d", "month", "last"] as const;
export type Period = (typeof PERIODS)[number];
export const GROUPS = ["person", "agent", "job", "compute", "day"] as const;
export type GroupKey = (typeof GROUPS)[number];
export type View = { period: Period; by: GroupKey };

const DAY_MS = 86_400_000;
const DEFAULTS: View = { period: "30d", by: "person" };

/** The address's view; a value this console does not know is the default. */
export function parseView(params: Pick<URLSearchParams, "get">): View {
  return {
    period: PERIODS.find((p) => p === params.get("period")) ?? DEFAULTS.period,
    by: GROUPS.find((g) => g === params.get("by")) ?? DEFAULTS.by,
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
  switch (by) {
    case "agent":
      return m.byAgent();
    case "job":
      return m.byJob();
    case "compute":
      return m.byCompute();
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

/** A row of the table. `id` shows under a name (or alone, when the answer has no name for it). */
export type Row = { key: string; name: string; note: string; known: boolean; figures: UsageGroup };

function rowOf(g: UsageGroup, by: GroupKey, locale?: string): Row {
  const row = (id: string | null | undefined, name: string | null | undefined, none: string, note = ""): Row => ({
    key: id ?? "",
    name: id == null ? none : name || id,
    note: id == null ? "" : note,
    known: id != null,
    figures: g,
  });
  switch (by) {
    case "agent":
      return row(g.agent, g.agent_name, m.noneAgent());
    case "job":
      return row(g.job, undefined, m.noneJob());
    case "compute":
      return row(g.compute, g.compute_name, m.noneCompute());
    case "day":
      return row(g.day, g.day ? dayText(g.day, locale) : undefined, "");
    default: {
      const kind = g.person_kind === "service" ? m.kindService() : g.person_kind === "agent" ? m.kindAgent() : "";
      return row(g.person, g.person_name, m.nonePerson(), kind);
    }
  }
}

/** The rows: days newest first, anything else by queries, most first (then by name, so the order is stable). */
export function rowsOf(groups: readonly UsageGroup[], by: GroupKey, locale?: string): Row[] {
  const rows = groups.map((g) => rowOf(g, by, locale));
  if (by === "day") return rows.sort((a, b) => b.key.localeCompare(a.key));
  return rows.sort((a, b) => b.figures.queries - a.figures.queries || a.name.localeCompare(b.name));
}
