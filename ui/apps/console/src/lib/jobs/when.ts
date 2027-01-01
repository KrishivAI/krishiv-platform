// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A day and a clock in few words, as the Jobs pages say them: "today at 06:00", "Yesterday, 06:00", "Thu 06:00".
// A schedule is written with a 24-hour clock, so its runs are too. Every day and time is in the reader's own zone: the
// profile's, else the browser's. Only the next run of a schedule that is written in another zone is in that one, named.
import * as m from "#lib/i18n/gen/jobs.ts";
import { timeZone } from "#lib/i18n/runtime.svelte.ts";

/** The calendar day of `t` in the reader's zone (or `zone`), as that day's start in UTC. */
function dayOf(t: number, zone = timeZone()): number {
  const parts = new Intl.DateTimeFormat("en-US-u-ca-gregory-nu-latn", {
    timeZone: zone,
    year: "numeric",
    month: "numeric",
    day: "numeric",
  }).formatToParts(t);
  const part = (type: string) => Number(parts.find((p) => p.type === type)?.value);
  return Date.UTC(part("year"), part("month") - 1, part("day"));
}
/** Days from today to the day of `t`, by the calendar: a day of 23 or 25 hours is one day. */
export const daysFrom = (now: number, t: number, zone = timeZone()): number =>
  (dayOf(t, zone) - dayOf(now, zone)) / 86_400_000;

export function clock(t: number, locale?: string, zone = timeZone(), seconds = false): string {
  return new Intl.DateTimeFormat(locale, {
    timeZone: zone,
    hour: "2-digit",
    minute: "2-digit",
    ...(seconds ? { second: "2-digit" } : {}),
    hourCycle: "h23",
  }).format(t);
}

/** The day alone, for days that are not today or beside it. A weekday names one day only within the next or last six. */
export function dayText(
  t: number,
  now: number,
  locale?: string,
  weekday: "short" | "long" = "long",
  zone = timeZone(),
): string {
  const away = Math.abs(daysFrom(now, t, zone));
  const yearOf = (at: number) => new Date(dayOf(at, zone)).getUTCFullYear();
  const year = yearOf(t) === yearOf(now) ? undefined : "numeric";
  return new Intl.DateTimeFormat(locale, {
    timeZone: zone,
    ...(away < 7 ? { weekday } : { day: "numeric", month: "short", ...(year ? { year } : {}) }),
  }).format(t);
}

/** Inside a sentence: "today at 06:00". Empty for a time that cannot be read. */
export function atText(iso: string | null | undefined, now: number, locale?: string, zone = timeZone()): string {
  const t = Date.parse(iso ?? "");
  if (!Number.isFinite(t)) return "";
  const time = clock(t, locale, zone);
  const away = daysFrom(now, t, zone);
  if (away === 0) return m.atToday({ time });
  if (away === 1) return m.atTomorrow({ time });
  if (away === -1) return m.atYesterday({ time });
  return m.atDay({ day: dayText(t, now, locale, "long", zone), time });
}

/**
 * The next run of a schedule written in `zone`, inside a sentence. Where that zone's clock says something else than the
 * reader's, it is the schedule's, with its zone ("tomorrow at 06:00 Europe/Berlin"): the settings beside it say the same
 * clock.
 */
export function nextText(iso: string, zone: string | undefined, now: number, locale?: string): string {
  const here = atText(iso, now, locale);
  if (!here || zone === undefined) return here;
  const t = Date.parse(iso);
  try {
    if (dayOf(t, zone) === dayOf(t) && clock(t, locale, zone) === clock(t, locale)) return here;
    return m.atZone({ at: atText(iso, now, locale, zone), zone });
  } catch {
    // A zone that this browser does not know.
    return here;
  }
}

/** As a name: "Today, 06:00". `among` are the times named beside it, this one too: when another one is in the same
 *  minute, the name has the seconds. */
export function nameText(
  iso: string | null | undefined,
  now: number,
  locale?: string,
  among: readonly (string | null | undefined)[] = [],
): string {
  const minute = (at: string | null | undefined) => Math.floor(Date.parse(at ?? "") / 60_000);
  const t = Date.parse(iso ?? "");
  if (!Number.isFinite(t)) return "";
  const time = clock(t, locale, timeZone(), among.filter((at) => minute(at) === minute(iso)).length > 1);
  const away = daysFrom(now, t);
  if (away === 0) return m.nameToday({ time });
  if (away === -1) return m.nameYesterday({ time });
  return m.nameDay({ day: dayText(t, now, locale), time });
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
