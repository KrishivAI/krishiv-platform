// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The dashboards' words: ranges, owners, numbers and times in the person's language.
import type { components } from "#lib/api/schema.gen.ts";
import { ApiError } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/dashboards-panel.ts";
import { readRange, type Unit } from "./choices.ts";
import type { Refresh } from "./document.ts";
import { change, type ChartData } from "./rows.ts";
import { DAY } from "./scale.ts";

const LAST: Readonly<Record<Unit, (v: { n: number }) => string>> = {
  m: m.lastMinutes,
  h: m.lastHours,
  d: m.lastDays,
  w: m.lastWeeks,
};

/** A range in words: "Last 24 h", or its two ends. */
export function rangeText(range: string, locale?: string): string {
  const r = readRange(range);
  if (!r) return range;
  if ("last" in r) return LAST[r.unit]({ n: r.last });
  const f = new Intl.DateTimeFormat(locale, { dateStyle: "medium", timeStyle: "short" });
  return f.formatRange(Date.parse(r.from), Date.parse(r.to));
}

const EVERY: Readonly<Record<Refresh, (() => string) | null>> = {
  off: null,
  one_minute: m.everyMinute,
  five_minutes: m.everyFive,
  fifteen_minutes: m.everyQuarter,
  one_hour: m.everyHour,
};
export const refreshText = (r: Refresh): string | null => EVERY[r]?.() ?? null;

/** A moment of today as its clock, an earlier one with its day; 24 hours, no seconds. */
export function clockText(at: number, now: number, locale?: string): string {
  const today = new Date(at).toDateString() === new Date(now).toDateString();
  return new Intl.DateTimeFormat(locale, {
    ...(today ? {} : { month: "short", day: "numeric" }),
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
  }).format(at);
}

type Owner = components["schemas"]["ObjectSummary"]["created_by"];
export const isMe = (owner: Owner, me: string | undefined): boolean => owner.kind === "person" && owner.id === me;

/** A number for a tile or a bar: whole up to a million, then compact; two decimals at most below a thousand. */
export function valueText(n: number, locale?: string): string {
  const size = Math.abs(n);
  if (size >= 1e15 || (size > 0 && size < 0.001)) {
    return new Intl.NumberFormat(locale, { notation: "scientific", maximumFractionDigits: 2 }).format(n);
  }
  if (size >= 1e6) return new Intl.NumberFormat(locale, { notation: "compact", maximumFractionDigits: 2 }).format(n);
  return new Intl.NumberFormat(
    locale,
    size >= 1 || size === 0 ? { maximumFractionDigits: size >= 1_000 ? 0 : 2 } : { maximumSignificantDigits: 3 },
  ).format(n);
}

/** A value in a tooltip: in full. */
export const fullText = (n: number | null, locale?: string): string =>
  n === null
    ? m.noValue()
    : new Intl.NumberFormat(
        locale,
        // Six decimals would read a small value that is not zero as 0.
        n !== 0 && Math.abs(n) < 1e-6
          ? { notation: "scientific", maximumFractionDigits: 6 }
          : { maximumFractionDigits: 6 },
      ).format(n);

/** An axis' tick: compact from ten thousand up. */
export function tickText(n: number, locale?: string): string {
  return new Intl.NumberFormat(
    locale,
    Math.abs(n) >= 10_000 ? { notation: "compact", maximumFractionDigits: 2 } : { maximumSignificantDigits: 6 },
  ).format(n);
}

/** The change against the period before, in words: the direction is never told by a mark or a colour alone. */
export function changeText(now: number, before: number, locale?: string): string {
  const c = change(now, before);
  if (c.way === "same") return m.noChange();
  const by =
    c.share === null
      ? valueText(Math.abs(c.by), locale)
      : new Intl.NumberFormat(locale, { style: "percent", maximumFractionDigits: 1 }).format(Math.abs(c.share));
  return c.way === "up" ? m.up({ by }) : m.down({ by });
}

const utc = (locale: string | undefined, o: Intl.DateTimeFormatOptions) =>
  new Intl.DateTimeFormat(locale, { ...o, timeZone: "UTC" });

/** A time tick: the clock within a day, the day at midnight and for whole days, the month or the year beyond. */
export function timeTick(at: number, ticks: readonly number[], locale?: string): string {
  const step = ticks.length > 1 ? (ticks[1] ?? 0) - (ticks[0] ?? 0) : DAY;
  if (step >= 360 * DAY) return utc(locale, { year: "numeric" }).format(at);
  if (step >= 28 * DAY) return utc(locale, { month: "short", year: "numeric" }).format(at);
  return at % DAY === 0
    ? utc(locale, { day: "numeric", month: "short" }).format(at)
    : utc(locale, { hour: "2-digit", minute: "2-digit" }).format(at);
}

/** A place on the x axis in full, for the tooltip and for a screen reader. */
export function atText(d: ChartData, i: number, locale?: string): string {
  if (d.axis !== "time") return d.names[i] ?? "";
  return utc(locale, d.clock ? { dateStyle: "medium", timeStyle: "short" } : { dateStyle: "medium" }).format(
    d.at[i] ?? 0,
  );
}

export const pointText = (d: ChartData, i: number, locale?: string): string =>
  m.pointText({
    at: atText(d, i, locale),
    values: d.series
      .map((s) => m.seriesText({ name: s.name, value: fullText(s.values[i] ?? null, locale) }))
      .join(", "),
  });

/** The text cut to about `width` px of the charts' 12 px letters, with an ellipsis. */
export function cut(text: string, width: number): string {
  const most = Math.max(1, Math.floor(width / 6.6));
  const letters = Array.from(text);
  return letters.length <= most ? text : `${letters.slice(0, Math.max(1, most - 1)).join("")}…`;
}

/** A panel the person may not read: the engine's permission classes, whichever object they name. */
export const notAllowed = (errorClass: string): boolean =>
  /PERMISSION|PRIVILEGE|NOT_ALLOWED|FORBIDDEN/i.test(errorClass);

/** No compute to run on: the person may not use it, or it is absent or hidden from them, which the server tells alike. */
export const noCompute = (error: unknown): boolean =>
  error instanceof ApiError && (error.status === 403 || error.errorClass === "KRISHIV_COMPUTE_NOT_FOUND");
