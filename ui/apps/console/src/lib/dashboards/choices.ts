// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the person chose on a dashboard, held in the address so that a link shows the same: `?range=` and one
// `?v.<name>=` for each variable. A choice left out is the document's own.
import type { Dashboard, Variable } from "./document.ts";

export type Choices = { range: string | null; variables: Record<string, string> };

/** The ranges offered first; the document's own joins them when it is another. */
export const PRESETS = ["last_1h", "last_24h", "last_7d", "last_30d"] as const;

const LAST = /^last_(\d{1,7})([mhdw])$/;
const MINUTES = { m: 1, h: 60, d: 1_440, w: 10_080 } as const;
/** The longest range the server takes: 3660 days. */
const LONGEST = 3_660 * MINUTES.d;
const INSTANT = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(:\d{2}(\.\d{1,9})?)?(Z|[+-]\d{2}:\d{2})$/;

/** The last instant that the server's calendar has. */
const LAST_INSTANT = Date.parse("9999-12-30T22:00:00.999Z");

/** Whether the calendar has this day (`2026-02-30` is none), and the server reads it. `Date` goes on to March. */
export function isDay(text: string): boolean {
  const [year = NaN, month = NaN, day = NaN] = text.split("-").map(Number);
  const at = new Date(0);
  at.setUTCFullYear(year, month - 1, day);
  return at.getUTCMonth() === month - 1 && at.getUTCDate() === day && at.getTime() <= LAST_INSTANT;
}

/** Whether an instant of the right form (day, time and zone) is one: its day, its time of day and its distance from UTC. */
export function isTime(text: string): boolean {
  const parts = /^(.{10}).(\d\d):(\d\d)(?::(\d\d))?.*?(?:Z|([+-])(\d\d):(\d\d))$/.exec(text);
  if (!parts) return false;
  const [hour = 0, minute = 0, second = 0] = parts.slice(2, 5).map((n) => Number(n ?? 0));
  const [far = 0, further = 0] = parts.slice(6, 8).map((n) => Number(n ?? 0));
  // The server takes no leap second, and no zone a day or more from UTC.
  if (hour > 23 || minute > 59 || second > 59 || far > 23 || further > 59) return false;
  const day = parts[1] ?? "";
  if (!isDay(day) && day !== "9999-12-31") return false;
  const [year = 0, month = 0, date = 0] = day.split("-").map(Number);
  const at = new Date(0);
  at.setUTCFullYear(year, month - 1, date);
  const minutes = hour * 60 + minute - (parts[5] === "-" ? -1 : 1) * (far * 60 + further);
  return at.getTime() + minutes * 60_000 + second * 1_000 <= LAST_INSTANT;
}

export type Unit = "m" | "h" | "d" | "w";
export type Range = { last: number; unit: Unit } | { from: string; to: string };

/** The server's range text: `last_24h`, or two RFC 3339 instants with a `/` between them. Null when it is neither. */
export function readRange(text: string | null): Range | null {
  if (text === null) return null;
  const last = LAST.exec(text);
  if (last) {
    const range = { last: Number(last[1]), unit: last[2] as Unit };
    const minutes = range.last * MINUTES[range.unit];
    return minutes >= 1 && minutes <= LONGEST ? range : null;
  }
  const [from = "", to = "", ...rest] = text.split("/");
  const good = (t: string) => INSTANT.test(t) && isTime(t) && Number.isFinite(Date.parse(t));
  const before = () => Date.parse(from) - Date.parse(to) || Number(finer(from)) - Number(finer(to));
  return rest.length === 0 && good(from) && good(to) && before() < 0 ? { from, to } : null;
}

/** The six digits after an instant's milliseconds, which a `Date` drops: the server compares two instants with them. */
const finer = (instant: string) => (/\.\d{3}(\d{1,6})/.exec(instant)?.[1] ?? "").padEnd(6, "0");

/** An instant of a range in UTC, cut to the microsecond as the server does when it runs. */
export function utcOf(instant: string): string {
  const utc = new Date(instant).toISOString();
  const more = finer(instant).slice(0, 3);
  return more === "000" ? utc : utc.replace("Z", `${more}Z`);
}

/** The ranges to offer, the document's own among them. */
export function offeredRanges(own: string | null): string[] {
  const range = readRange(own);
  return own !== null && range && "last" in range && !(PRESETS as readonly string[]).includes(own)
    ? [...PRESETS, own]
    : [...PRESETS];
}

const key = (name: string) => `v.${name}`;

/** Whether a value can be sent: one that is not in a list's values would fail the whole run. */
const fits = (v: Variable, value: string): boolean => v.kind.type !== "list" || v.kind.values.includes(value);

/** The choices in the address, without those the document does not know or the server would refuse. */
export function readChoices(params: Pick<URLSearchParams, "get">, d: Dashboard): Choices {
  const range = params.get("range");
  const variables: Record<string, string> = {};
  for (const v of d.variables) {
    const value = params.get(key(v.name));
    if (value !== null && fits(v, value)) variables[v.name] = value;
  }
  return { range: d.time_range !== null && readRange(range) ? range : null, variables };
}

/** The address's query string for the choices, with those that are the document's own left out. */
export function choiceSearch(c: Choices, d: Dashboard): string {
  const params = new URLSearchParams();
  if (c.range !== null && c.range !== d.time_range) params.set("range", c.range);
  for (const v of d.variables) {
    // Its own value only: a name such as `constructor` would read one from Object.prototype.
    const value = Object.hasOwn(c.variables, v.name) ? c.variables[v.name] : undefined;
    if (value === undefined || value === v.default) continue;
    // An empty text is a value of its own; for a list or a query it means "all", which is sent by leaving it out.
    if (value === "" && (v.kind.type !== "text" || v.default === null)) continue;
    params.set(key(v.name), value);
  }
  const search = params.toString();
  return search === "" ? "" : `?${search}`;
}

/** The body of the run: only what was chosen. */
export function runBody(c: Choices): { variables: Record<string, string>; time_range?: string } {
  return { variables: c.variables, ...(c.range === null ? {} : { time_range: c.range }) };
}

/** A `datetime-local` value (the browser's own zone) as an instant, or null when it is incomplete. */
export function instantOf(local: string): string | null {
  const at = local === "" ? NaN : new Date(local).getTime();
  return Number.isFinite(at) ? new Date(at).toISOString() : null;
}

/** An instant as a `datetime-local` value in the browser's own zone. */
export function localOf(instant: string): string {
  const d = new Date(instant);
  const two = (n: number) => String(n).padStart(2, "0");
  return `${String(d.getFullYear()).padStart(4, "0")}-${two(d.getMonth() + 1)}-${two(d.getDate())}T${two(d.getHours())}:${two(d.getMinutes())}`;
}
