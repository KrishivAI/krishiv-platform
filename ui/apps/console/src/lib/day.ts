// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A date in words, as a list's line says it.

/** "30 March", and the year when it is another one. */
export function dayText(iso: string, now: number, locale: string, timeZone: string | undefined): string {
  const year = new Intl.DateTimeFormat("en", { timeZone, year: "numeric" });
  const other = year.format(Date.parse(iso)) !== year.format(now);
  return new Intl.DateTimeFormat(locale, {
    timeZone,
    day: "numeric",
    month: "long",
    ...(other && { year: "numeric" }),
  }).format(Date.parse(iso));
}
