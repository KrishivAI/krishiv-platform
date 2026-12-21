// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The audit trail's search: its filters, the address that holds them, and the query they ask. A search of other
// people's records leaves a record itself, so a search has a fixed end (`asOf`) and runs when a person asks for it.
import type { components, operations } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/audit.ts";

export type AuditEntry = components["schemas"]["AuditEntry"];
export type AuditParty = components["schemas"]["AuditParty"];
type AuditQuery = NonNullable<operations["search_audit"]["parameters"]["query"]>;
export type AuditPage = { items: AuditEntry[]; next_page_token?: string | null };

export const TIMES = ["1h", "24h", "7d", "30d", "dates"] as const;
export type AuditTime = (typeof TIMES)[number];
export const OUTCOMES = ["allowed", "denied", "failed"] as const;

const HOUR = 3_600_000;
const SPAN: Record<Exclude<AuditTime, "dates">, number> = {
  "1h": HOUR,
  "24h": 24 * HOUR,
  "7d": 7 * 24 * HOUR,
  "30d": 30 * 24 * HOUR,
};
/** The most days one search may cover: calendar days, as 31 days last an hour longer when summer time ends. */
const MAX_DAYS = 31;

/** A search as the form holds it; "" is "not set". `from` and `to` are days (`2026-12-01`), used with `dates`. */
export type AuditFilters = {
  principal: string;
  actor: string;
  action: string;
  object_kind: string;
  object_id: string;
  outcome: string;
  time: AuditTime;
  from: string;
  to: string;
};

export const NO_FILTERS: AuditFilters = {
  principal: "",
  actor: "",
  action: "",
  object_kind: "",
  object_id: "",
  outcome: "",
  time: "24h",
  from: "",
  to: "",
};

const TEXT = ["principal", "actor", "action", "object_kind", "object_id", "outcome"] as const;

export function filtersOf(search: URLSearchParams): AuditFilters {
  const f = { ...NO_FILTERS };
  for (const k of TEXT) f[k] = (search.get(k) ?? "").trim();
  const time = search.get("time");
  f.time = TIMES.find((t) => t === time) ?? NO_FILTERS.time;
  if (f.time === "dates") {
    f.from = search.get("from") ?? "";
    f.to = search.get("to") ?? "";
  }
  return f;
}

/** The address's query string (`?…`, or "" for the default search). */
export function searchOf(f: AuditFilters): string {
  const q = new URLSearchParams();
  for (const k of TEXT) if (f[k].trim()) q.set(k, f[k].trim());
  if (f.time !== NO_FILTERS.time) q.set("time", f.time);
  if (f.time === "dates") {
    if (f.from) q.set("from", f.from);
    if (f.to) q.set("to", f.to);
  }
  const s = q.toString();
  return s ? `?${s}` : "";
}

/** One object's history: the search any object's page may link to. */
export function objectHistory(kind: string, id: string): AuditFilters {
  return { ...NO_FILTERS, object_kind: kind, object_id: id, time: "30d" };
}

/** The start of a day in the reader's zone, `plus` days later; NaN for a text that is no day. */
function dayStart(day: string, plus = 0): number {
  const d = /^(\d{4})-(\d\d)-(\d\d)$/.exec(day);
  if (!d) return NaN;
  return new Date(Number(d[1]), Number(d[2]) - 1, Number(d[3]) + plus).getTime();
}

function range(f: AuditFilters, asOf: number): { from: number; to: number } {
  if (f.time !== "dates") return { from: asOf - SPAN[f.time], to: asOf };
  return { from: dayStart(f.from), to: Math.min(dayStart(f.to, 1), asOf) };
}

/** What is wrong with the dates, or "" when the search can run. */
export function problemOf(f: AuditFilters, asOf: number): string {
  const { from, to } = range(f, asOf);
  if (!Number.isFinite(from) || !Number.isFinite(to)) return m.datesMissing();
  if (from >= to) return m.datesOrder();
  return f.time === "dates" && to > dayStart(f.from, MAX_DAYS) ? m.datesLong() : "";
}

/** The API's query for a search that ends at `asOf`; every page of one search asks for the same times. */
export function paramsOf(f: AuditFilters, asOf: number) {
  const { from, to } = range(f, asOf);
  const set = Object.fromEntries(TEXT.filter((k) => f[k]).map((k) => [k, f[k]]));
  return {
    // An outcome typed into the address goes as it is: the server says which ones it knows.
    ...(set as Pick<AuditQuery, (typeof TEXT)[number]>),
    from: new Date(from).toISOString(),
    to: new Date(to).toISOString(),
  };
}

/** The names the action field suggests: each action, and each start that covers more than one of them. */
export function suggestions(actions: readonly { action: string }[]): string[] {
  const starts = new Map<string, number>();
  for (const { action } of actions) {
    for (let i = action.indexOf("."); i >= 0; i = action.indexOf(".", i + 1)) {
      const s = action.slice(0, i + 1);
      starts.set(s, (starts.get(s) ?? 0) + 1);
    }
  }
  const many = [...starts].filter(([, n]) => n > 1).map(([s]) => s);
  return [...many, ...actions.map((a) => a.action)].sort();
}

export const partyName = (p: AuditParty): string => p.name || p.id;

/** Who acted: the person, else what the platform or the engine did itself; a refused sign-in has nobody. */
export function whoText(e: AuditEntry): string {
  if (e.principal) return partyName(e.principal);
  return e.outcome === "allowed" ? m.platform() : m.nobody();
}

export function outcomeText(outcome: string): string {
  if (outcome === "allowed") return m.outcomeAllowed();
  if (outcome === "denied") return m.outcomeDenied();
  return outcome === "failed" ? m.outcomeFailed() : outcome;
}

export function outcomeTone(outcome: string): string {
  if (outcome === "allowed") return "k-badge--ok";
  return outcome === "denied" ? "k-badge--warn" : outcome === "failed" ? "k-badge--err" : "";
}

export function timeText(iso: string, locale?: string, zone = false): string {
  const t = Date.parse(iso);
  if (!Number.isFinite(t)) return iso;
  return new Intl.DateTimeFormat(locale, {
    year: "numeric",
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    ...(zone ? { timeZoneName: "short" } : {}),
  }).format(t);
}

/** Free JSON as text; "" when there is nothing in it. */
export function jsonText(value: unknown): string {
  if (value === null || value === undefined) return "";
  if (typeof value === "object" && Object.keys(value).length === 0) return "";
  return JSON.stringify(value, null, 2);
}

/** A changed field's value: a secret is recorded only as changed. */
export function valueText(value: unknown): string {
  if (value === null || value === undefined) return m.unset();
  if (value === "<changed>") return m.secretChanged();
  return typeof value === "string" ? value : JSON.stringify(value);
}
