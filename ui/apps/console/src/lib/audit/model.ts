// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The audit trail's search: its filters, the address that holds them, and the query they ask. A search of other
// people's records leaves a record itself, so a search has a fixed end (`asOf`) and runs when a person asks for it.
import type { components, operations } from "#lib/api/schema.gen.ts";
import { type AuditFilters, type AuditTime, TEXT } from "#lib/audit/search.ts";
import * as m from "#lib/i18n/gen/audit.ts";
import { timeZone } from "#lib/i18n/runtime.svelte.ts";

export * from "#lib/audit/search.ts";

export type AuditEntry = components["schemas"]["AuditEntry"];
export type AuditParty = components["schemas"]["AuditParty"];
type AuditQuery = NonNullable<operations["search_audit"]["parameters"]["query"]>;
export type AuditPage = { items: AuditEntry[]; next_page_token?: string | null };

export const OUTCOMES = ["allowed", "denied", "failed"] as const;

const HOUR = 3_600_000;
const SPAN: Record<Exclude<AuditTime, "dates" | "today">, number> = {
  "1h": HOUR,
  "24h": 24 * HOUR,
  "7d": 7 * 24 * HOUR,
  "30d": 30 * 24 * HOUR,
};
/** The most days one search may cover: calendar days, as 31 days last an hour longer when summer time ends. */
const MAX_DAYS = 31;

/** What the reader's clock shows at `at`, as if it were UTC. */
function wall(at: number): number {
  const parts = new Intl.DateTimeFormat("en-US", {
    timeZone: timeZone(),
    hourCycle: "h23",
    year: "numeric",
    month: "numeric",
    day: "numeric",
    hour: "numeric",
    minute: "numeric",
    second: "numeric",
  }).formatToParts(at);
  const n = (type: string) => Number(parts.find((p) => p.type === type)?.value);
  return Date.UTC(n("year"), n("month") - 1, n("day"), n("hour"), n("minute"), n("second"));
}

/** The reader's calendar day of an instant: `2026-12-01`. */
export const dayKey = (at: number): string => new Date(wall(at)).toISOString().slice(0, 10);

/** The start of a day in the reader's zone, `plus` days later; NaN for a text that is no day. */
function dayStart(day: string, plus = 0): number {
  const d = /^(\d{4})-(\d\d)-(\d\d)$/.exec(day);
  if (!d) return NaN;
  const start = Date.UTC(Number(d[1]), Number(d[2]) - 1, Number(d[3]) + plus);
  // The zone's distance from UTC may be another one at the day's start than at this first guess.
  const guess = start - (wall(start) - start);
  return start - (wall(guess) - guess);
}

function range(f: AuditFilters, asOf: number): { from: number; to: number } {
  if (f.time === "today") return { from: dayStart(dayKey(asOf)), to: asOf };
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

export const partyName = (p: AuditParty): string => p.name || p.id;

/** The name of what was acted on: the record's own, else today's name of a person or team, which records keep by id. */
export const objectName = (e: AuditEntry, names: ReadonlyMap<string, string>): string =>
  e.object?.name || names.get(e.object?.id ?? "") || "";

export function outcomeText(outcome: string): string {
  if (outcome === "allowed") return m.outcomeAllowed();
  if (outcome === "denied") return m.outcomeDenied();
  return outcome === "failed" ? m.outcomeFailed() : outcome;
}

export function timeText(iso: string, locale?: string, zone = false): string {
  const t = Date.parse(iso);
  if (!Number.isFinite(t)) return iso;
  return new Intl.DateTimeFormat(locale, {
    timeZone: timeZone(),
    year: "numeric",
    month: "short",
    day: "numeric",
    hour: "numeric",
    minute: "2-digit",
    second: "2-digit",
    ...(zone ? { timeZoneName: "short" } : {}),
  }).format(t);
}

const PROGRAMS = [
  [/Edg\//, "Edge"],
  [/OPR\//, "Opera"],
  [/Firefox\//, "Firefox"],
  [/Chrome\//, "Chrome"],
  [/Safari\//, "Safari"],
] as const;
const SYSTEMS = [
  [/iPhone|iPad/, "iOS"],
  [/Android/, "Android"],
  [/Windows/, "Windows"],
  [/Mac OS X/, "macOS"],
  [/Linux/, "Linux"],
] as const;

/** "Firefox on Linux" for a browser, the first word ("krishiv-cli/0.2.0") for another program. */
export function programText(agent: string): string {
  const program = PROGRAMS.find(([is]) => is.test(agent))?.[1];
  if (!program) return agent.split(" ", 1)[0] ?? "";
  const system = SYSTEMS.find(([is]) => is.test(agent))?.[1];
  return system ? m.onSystem({ program, system }) : program;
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
