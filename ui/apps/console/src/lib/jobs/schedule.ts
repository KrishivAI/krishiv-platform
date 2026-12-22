// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Schedule page's week: the server's coming fires (`GET …/jobs/fires`) put in the days and hours of the person's
// own zone. One trigger's fires of a day are one entry with a count, so a job that runs every minute is one entry.
import type { JobFire } from "./model.ts";

/** The days the page shows, today first. */
export const WEEK_DAYS = 7;

/** One trigger's fires of one day. */
export type Planned = {
  key: string;
  jobId: string;
  jobName: string;
  /** The day's first fire (RFC 3339) and how many the day has. */
  at: string;
  count: number;
  paused: boolean;
  /** The trigger's zone, and the first fire's time of day in it. */
  zone: string;
  zoneTime: string;
  /** The asked time of day of a fire that moved, because the clocks skipped it. */
  movedFrom?: string;
  /** A fire's time of day comes twice that day, and this is the first. */
  firstOfTwo: boolean;
};

export type WeekDay = {
  start: number;
  /** How much longer (or, below 0, shorter) than 24 hours the day is: the clocks change on it. */
  shift: number;
  planned: Planned[];
  /** All of the day's fires are read; a later page may hold more when not. */
  complete: boolean;
};

const DAY_MS = 86_400_000;
const MINUTE_MS = 60_000;

/** A zone's calendar: an instant's hour and day there, the day as the UTC midnight of the same date. */
function calendar(zone: string): (t: number) => { hour: number; day: number } {
  const format = new Intl.DateTimeFormat("en-US-u-ca-gregory-nu-latn", {
    timeZone: zone,
    hourCycle: "h23",
    year: "numeric",
    month: "numeric",
    day: "numeric",
    hour: "numeric",
  });
  return (t) => {
    const parts = format.formatToParts(t);
    const of = (type: string) => Number(parts.find((p) => p.type === type)?.value);
    return { hour: of("hour"), day: Date.UTC(of("year"), of("month") - 1, of("day")) };
  };
}

/** The hour of the day an instant has in `zone`. */
export function hourIn(zone: string): (at: string) => number {
  const at = calendar(zone);
  return (t) => at(Date.parse(t)).hour;
}

/** The first minute of the date `day` (UTC midnight of it), found by halving: no zone is further than 14 hours from UTC,
 * and a date whose midnight a clock change skips starts at the first minute it has. */
function firstMinute(at: ReturnType<typeof calendar>, day: number): number {
  let before = day / MINUTE_MS - 15 * 60;
  let from = day / MINUTE_MS + 15 * 60;
  while (from - before > 1) {
    const mid = Math.floor((before + from) / 2);
    if (at(mid * MINUTE_MS).day < day) before = mid;
    else from = mid;
  }
  return from * MINUTE_MS;
}

/** The date `t` falls on in `zone`, as UTC midnight of it. */
export const dateIn = (t: number, zone: string): number => calendar(zone)(t).day;

/** When the date `day` (UTC midnight of it) starts in `zone`. */
export const dayStart = (day: number, zone: string): number => firstMinute(calendar(zone), day);

/**
 * The starts of the days in `zone`, from today's to the one that ends the last day: one more than there are days.
 * Each is the first minute that has the day's date there, so a day that starts at 01:00 (the clocks skip its
 * midnight) starts then.
 */
export function weekBounds(now: number, zone: string): number[] {
  const at = calendar(zone);
  const today = at(now).day;
  return Array.from({ length: WEEK_DAYS + 1 }, (_, i) => firstMinute(at, today + i * DAY_MS));
}

/**
 * The days between `bounds` with their fires, each day's soonest first. `fires` come oldest first; those before `now`
 * are left out. `more` says the server has a next page, so a day the last fire read does not pass is not complete.
 */
export function weekOf(fires: readonly JobFire[], bounds: readonly number[], now: number, more: boolean): WeekDay[] {
  const last = fires.at(-1);
  const readTo = !more ? Infinity : last ? Date.parse(last.fire_time) : -Infinity;
  return bounds.slice(0, -1).map((start, i) => {
    const end = bounds[i + 1] ?? start;
    const planned = new Map<string, Planned>();
    for (const f of fires) {
      const t = Date.parse(f.fire_time);
      if (t < now || t < start || t >= end) continue;
      const seen = planned.get(f.trigger_id);
      const entry: Planned = seen ?? {
        key: f.trigger_id,
        jobId: f.job_id,
        jobName: f.job_name,
        at: f.fire_time,
        count: 0,
        paused: f.paused,
        zone: f.time_zone,
        zoneTime: f.local_time.slice(11, 16),
        firstOfTwo: false,
      };
      entry.count += 1;
      if (f.dst === "gap_moved" && f.asked_local_time) entry.movedFrom ??= f.asked_local_time.slice(11, 16);
      if (f.dst === "overlap_first") entry.firstOfTwo = true;
      if (!seen) planned.set(f.trigger_id, entry);
    }
    return { start, shift: end - start - DAY_MS, planned: [...planned.values()], complete: readTo >= end };
  });
}

/** The local hours in which an entry starts, in order: the calendar's rows. */
export function weekHours(days: readonly WeekDay[], hourOf: (at: string) => number): number[] {
  return [...new Set(days.flatMap((d) => d.planned.map((p) => hourOf(p.at))))].sort((a, b) => a - b);
}
