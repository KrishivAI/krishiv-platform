// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The audit trail's search: its filters, the address that holds them, and the query they ask. A search of other
// people's records leaves a record itself, so a search has a fixed end (`asOf`) and runs when a person asks for it.
import type { components, operations } from "#lib/api/schema.gen.ts";
import { type AuditFilters, type AuditTime, TEXT } from "#lib/audit/search.ts";
import * as m from "#lib/i18n/gen/audit.ts";

export * from "#lib/audit/search.ts";

export type AuditEntry = components["schemas"]["AuditEntry"];
export type AuditParty = components["schemas"]["AuditParty"];
type AuditQuery = NonNullable<operations["search_audit"]["parameters"]["query"]>;
export type AuditPage = { items: AuditEntry[]; next_page_token?: string | null };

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

/** The name of what was acted on: the record's own, else today's name of a person or team, which records keep by id. */
export const objectName = (e: AuditEntry, names: ReadonlyMap<string, string>): string =>
  e.object?.name || names.get(e.object?.id ?? "") || "";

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
