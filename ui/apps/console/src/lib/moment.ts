// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A moment as a line says it: "today at 08:31", "yesterday at 17:02", "on Nov 12, 2026". The calendar is the viewer's.
import * as m from "#lib/i18n/gen/moments.ts";
import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";

/** The calendar day of an instant in the viewer's time zone, as a number of days. */
function dayOf(at: number): number {
  const parts = new Intl.DateTimeFormat("en-US", {
    timeZone: timeZone(),
    year: "numeric",
    month: "numeric",
    day: "numeric",
  }).formatToParts(at);
  const n = (type: string) => Number(parts.find((p) => p.type === type)?.value);
  return Date.UTC(n("year"), n("month") - 1, n("day")) / 86_400_000;
}

export function momentText(iso: string, now: number): string {
  const at = Date.parse(iso);
  const time = new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), timeStyle: "short" }).format(at);
  const days = dayOf(now) - dayOf(at);
  if (days === 0) return m.today({ time });
  if (days === 1) return m.yesterday({ time });
  return m.onDate({
    date: new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }).format(at),
  });
}
