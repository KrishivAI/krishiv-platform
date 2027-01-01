// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// When a backup was made and when the next ones are, as the System page's rows say it.
import { dayText } from "#lib/day.ts";
import * as m from "#lib/i18n/gen/system.ts";
import { pickOf } from "#lib/jobs/cron.ts";
import type { BackupSchedule } from "./backups.ts";

/** Where and in which language the page is read. */
export interface Reader {
  now: number;
  locale: string;
  timeZone: string | undefined;
}

/** The calendar day as a number of days, in the person's zone. */
const dayNumber = (at: number, timeZone: string | undefined) =>
  Date.parse(new Intl.DateTimeFormat("en-CA", { timeZone, dateStyle: "short" }).format(at)) / 86_400_000;

/** "Today at 02:00", "Yesterday at 02:00", "28 December at 02:00". */
export function madeText(iso: string, { now, locale, timeZone }: Reader): string {
  const at = Date.parse(iso);
  const time = new Intl.DateTimeFormat(locale, { timeZone, timeStyle: "short" }).format(at);
  const days = dayNumber(now, timeZone) - dayNumber(at, timeZone);
  if (days === 0) return m.todayAt({ time });
  if (days === 1) return m.yesterdayAt({ time });
  return m.dayAt({ day: dayText(iso, now, locale, timeZone), time });
}

/** "Every day at 02:00", with the zone when it is not the person's; the text itself for what only cron says. */
export function scheduleText(s: Pick<BackupSchedule, "enabled" | "cron" | "timezone">, reader: Reader): string {
  if (!s.enabled) return m.off();
  const schedule = repeats(s.cron, reader.locale);
  const own = reader.timeZone ?? new Intl.DateTimeFormat().resolvedOptions().timeZone;
  return s.timezone === own ? schedule : m.inZone({ schedule, zone: s.timezone });
}

function repeats(cron: string, locale: string): string {
  const pick = pickOf(cron);
  const written = (at: number, options: Intl.DateTimeFormatOptions) =>
    new Intl.DateTimeFormat(locale, { ...options, timeZone: "UTC" }).format(at);
  const time = written(Date.UTC(2023, 0, 1, pick.hour, pick.minute), { timeStyle: "short" });
  switch (pick.repeat) {
    case "hourly":
      return m.hourly({ minute: String(pick.minute) });
    case "daily":
      return m.daily({ time });
    case "weekdays":
      return m.weekdays({ time });
    case "weekly":
      // 1 January 2023 was a Sunday, cron's day 0.
      return m.weekly({ weekday: written(Date.UTC(2023, 0, 1 + pick.weekday), { weekday: "long" }), time });
    case "monthly":
      return m.monthly({ day: String(pick.day), time });
    default:
      return cron.trim();
  }
}
