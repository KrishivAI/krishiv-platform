// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// When something started, and how often a live answer is read again. Apart from `model.ts`, whose texts a job's run
// page has no use for.

/** The live block reads again this often while the page is visible (no `query.state` event in phase 1). */
export const LIVE_POLL_MS = 5_000;

/** When it started: the clock for today, the date and the clock for an earlier day (the window reaches 30 days). */
export function startedText(iso: string, now: number, locale?: string): string {
  const t = Date.parse(iso);
  if (!Number.isFinite(t)) return "";
  const sameDay = new Date(t).toDateString() === new Date(now).toDateString();
  const opts: Intl.DateTimeFormatOptions = sameDay
    ? { hour: "2-digit", minute: "2-digit", second: "2-digit" }
    : { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" };
  return new Intl.DateTimeFormat(locale, opts).format(t);
}
