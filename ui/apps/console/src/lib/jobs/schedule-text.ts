// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A schedule of the job form in words, by the picker's own choices; cron text the picker cannot say stays as it is.
import * as em from "#lib/i18n/gen/jobs-edit.ts";
import { pickOf, timeOf, type Repeat } from "#lib/jobs/cron.ts";

export const REPEAT_LABELS: Record<Repeat, () => string> = {
  hourly: em.repeatHourly,
  daily: em.repeatDaily,
  weekdays: em.repeatWeekdays,
  weekly: em.repeatWeekly,
  monthly: em.repeatMonthly,
  cron: em.repeatCron,
};

/** The name of cron's weekday `day` (0 is Sunday): 1 January 2023 was a Sunday. */
export function weekdayName(day: number, locale: string): string {
  const name = new Intl.DateTimeFormat(locale, { weekday: "long", timeZone: "UTC" });
  return name.format(new Date(Date.UTC(2023, 0, 1 + day)));
}

/** "Every week, Monday, 02:00"; the text itself for a schedule only cron says. */
export function repeatText(expression: string, locale: string): string {
  const pick = pickOf(expression);
  if (pick.repeat === "cron") return expression.trim() || REPEAT_LABELS.cron();
  const at = pick.repeat === "hourly" ? em.summaryMinute({ minute: String(pick.minute) }) : timeOf(pick);
  const day =
    pick.repeat === "weekly"
      ? [weekdayName(pick.weekday, locale)]
      : pick.repeat === "monthly"
        ? [em.summaryDay({ day: String(pick.day) })]
        : [];
  return [REPEAT_LABELS[pick.repeat](), ...day, at].join(", ");
}
