// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A day and a clock in few words, as the Jobs pages say them: "today at 06:00", "Yesterday, 06:00", "Thu 06:00".
// A schedule is written with a 24-hour clock, so its runs are too. Every day and time is in the reader's own zone: the
// profile's, else the browser's.
import * as m from "#lib/i18n/gen/jobs.ts";
import { timeZone } from "#lib/i18n/runtime.svelte.ts";

/** The calendar day of `t` in the reader's zone, as that day's start in UTC. */
function dayOf(t: number): number {
  const parts = new Intl.DateTimeFormat("en-US-u-ca-gregory-nu-latn", {
    timeZone: timeZone(),
    year: "numeric",
    month: "numeric",
    day: "numeric",
  }).formatToParts(t);
  const part = (type: string) => Number(parts.find((p) => p.type === type)?.value);
  return Date.UTC(part("year"), part("month") - 1, part("day"));
}
/** Days from today to the day of `t`, by the calendar: a day of 23 or 25 hours is one day. */
export const daysFrom = (now: number, t: number): number => (dayOf(t) - dayOf(now)) / 86_400_000;

export function clock(t: number, locale?: string, seconds = false): string {
  return new Intl.DateTimeFormat(locale, {
    timeZone: timeZone(),
    hour: "2-digit",
    minute: "2-digit",
    ...(seconds ? { second: "2-digit" } : {}),
    hourCycle: "h23",
  }).format(t);
}

/** The day alone, for days that are not today or beside it. A weekday names one day only within the next or last six. */
export function dayText(t: number, now: number, locale?: string, weekday: "short" | "long" = "long"): string {
  const away = Math.abs(daysFrom(now, t));
  const year = new Date(dayOf(t)).getUTCFullYear() === new Date(dayOf(now)).getUTCFullYear() ? undefined : "numeric";
  return new Intl.DateTimeFormat(locale, {
    timeZone: timeZone(),
    ...(away < 7 ? { weekday } : { day: "numeric", month: "short", ...(year ? { year } : {}) }),
  }).format(t);
}

/** Inside a sentence: "today at 06:00". Empty for a time that cannot be read. */
export function atText(iso: string | null | undefined, now: number, locale?: string): string {
  const t = Date.parse(iso ?? "");
  if (!Number.isFinite(t)) return "";
  const time = clock(t, locale);
  const away = daysFrom(now, t);
  if (away === 0) return m.atToday({ time });
  if (away === 1) return m.atTomorrow({ time });
  if (away === -1) return m.atYesterday({ time });
  return m.atDay({ day: dayText(t, now, locale), time });
}

/** As a name: "Today, 06:00". */
export function nameText(iso: string | null | undefined, now: number, locale?: string, seconds = false): string {
  const t = Date.parse(iso ?? "");
  if (!Number.isFinite(t)) return "";
  const time = clock(t, locale, seconds);
  const away = daysFrom(now, t);
  if (away === 0) return m.nameToday({ time });
  if (away === -1) return m.nameYesterday({ time });
  return m.nameDay({ day: dayText(t, now, locale), time });
}

/** The names of runs that show side by side, by their ids: when each was queued. Those that would have one name have
 *  the seconds too, and those still alike the end of their id. */
export function runNames(
  runs: readonly { id: string; queued_at?: string | null }[],
  now: number,
  locale?: string,
): Map<string, string> {
  const names = new Map<string, string>();
  let left = [...new Map(runs.map((r) => [r.id, r])).values()];
  const name = (r: (typeof left)[number], seconds: boolean) => nameText(r.queued_at, now, locale, seconds) || r.id;
  for (const seconds of [false, true]) {
    const said = left.map((r) => name(r, seconds));
    left = left.filter((r, i) => {
      const text = said[i] ?? "";
      const alike = said.indexOf(text) !== said.lastIndexOf(text);
      if (!alike) names.set(r.id, text);
      return alike;
    });
  }
  for (const r of left) names.set(r.id, `${name(r, true)} · ${r.id.slice(-6)}`);
  return names;
}

/** At the end of a row: "Thu 06:00", and the date from a week on. */
export function shortText(iso: string, now: number, locale?: string): string {
  const t = Date.parse(iso);
  if (!Number.isFinite(t)) return "";
  return m.shortDay({ day: dayText(t, now, locale, "short"), time: clock(t, locale) });
}

/** Under a chart: "11 Dec", or "today". */
export function dateText(t: number, now: number, locale?: string): string {
  if (daysFrom(now, t) === 0) return m.dayToday();
  return new Intl.DateTimeFormat(locale, { timeZone: timeZone(), day: "numeric", month: "short" }).format(t);
}

/** How long something took, in whole words: "46 seconds", "2 minutes 5 seconds", "1 hour 3 minutes". */
export function longText(ms: number, locale?: string): string {
  const say = (value: number, unit: string) =>
    new Intl.NumberFormat(locale, { style: "unit", unit, unitDisplay: "long", maximumFractionDigits: 1 }).format(value);
  if (ms < 950) return say(Math.round(ms / 100) / 10, "second");
  const seconds = Math.round(ms / 1000);
  if (seconds < 60) return say(seconds, "second");
  const [big, small, unit, rest] =
    seconds < 3600
      ? [Math.floor(seconds / 60), seconds % 60, "minute", "second"]
      : [Math.floor(seconds / 3600), Math.floor((seconds % 3600) / 60), "hour", "minute"];
  return small ? `${say(big, unit)} ${say(small, rest)}` : say(big, unit);
}
