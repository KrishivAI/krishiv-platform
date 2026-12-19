// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// When a grant ends: an instant shown in, and read from, the time zone the console shows dates in. A
// `datetime-local` field carries no zone, so its text is turned into an instant here.
import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";

/** The zone dates are shown in, by name. */
export const zoneName = (): string => timeZone() ?? new Intl.DateTimeFormat().resolvedOptions().timeZone;

/** An instant as the page shows it: date and time, to the minute. */
export const endText = (iso: string): string =>
  new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }).format(
    new Date(iso),
  );

/** Whether an end has passed at `now`; a grant without one never ends. */
export const ended = (iso: string | undefined, now: number): boolean => iso !== undefined && Date.parse(iso) <= now;

/** An instant as a `datetime-local` field's value (`2026-12-01T09:30`) in `zone`. */
export function toLocal(at: number, zone: string): string {
  const parts = new Intl.DateTimeFormat("en-US", {
    timeZone: zone,
    calendar: "gregory",
    numberingSystem: "latn",
    hourCycle: "h23",
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
  }).formatToParts(at);
  const of = (type: string) => parts.find((p) => p.type === type)?.value ?? "";
  return `${of("year").padStart(4, "0")}-${of("month")}-${of("day")}T${of("hour")}:${of("minute")}`;
}

/**
 * The instant a `datetime-local` value names in `zone`; `undefined` when it is no date and time. Where clocks go back
 * a time happens twice: the first one is meant, so that access never lasts longer than it reads. A time clocks skip
 * moves on by the hour skipped.
 */
export function fromLocal(text: string, zone: string): number | undefined {
  const wall = /^\d{4,}-\d\d-\d\dT\d\d:\d\d/.test(text) ? Date.parse(`${text.slice(0, 16)}Z`) : NaN;
  if (Number.isNaN(wall)) return undefined;
  // The zone's offsets a day before and a day after: they differ only around a change of clocks.
  const offset = (at: number) => Date.parse(`${toLocal(at, zone)}Z`) - at;
  const day = 86_400_000;
  const before = wall - offset(wall - day);
  const after = wall - offset(wall + day);
  const there = [before, after].filter((at) => toLocal(at, zone) === text.slice(0, 16));
  return there.length > 0 ? Math.min(...there) : before;
}
