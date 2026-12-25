// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What Monitoring shows of the failure causes answer: a week's name, the share of its failures a rule explained and
// its causes in words. The server's cause words are open, so one this console does not know is shown as it is. Pure
// functions, so every case is unit-tested without a page.
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/health.ts";

export type Coverage = components["schemas"]["RuleCoverage"];
export type Week = components["schemas"]["CoverageWeek"];

/** How many of a week's causes its row names; the others are one count. */
export const CAUSES_SHOWN = 3;

const CAUSES: Readonly<Record<string, () => string>> = {
  query_error: m.causeQueryError,
  data_error: m.causeDataError,
  permission: m.causePermission,
  not_found: m.causeNotFound,
  out_of_memory: m.causeOutOfMemory,
  time_limit: m.causeTimeLimit,
  compute_stopped: m.causeComputeStopped,
  compute_lost: m.causeComputeLost,
  storage: m.causeStorage,
  network: m.causeNetwork,
  platform_fault: m.causePlatformFault,
  engine_fault: m.causeEngineFault,
};

export function causeName(cause: string): string {
  return Object.hasOwn(CAUSES, cause) ? (CAUSES[cause] as () => string)() : cause;
}

/** The share of a week's diagnosed failures that a rule explained, in whole percent; nothing when none is diagnosed.
 * 0 and 100 mean none and all: a share that only rounds to them is 1 or 99. */
export function explainedPercent(w: Pick<Week, "explained" | "unexplained">): number | undefined {
  const diagnosed = w.explained + w.unexplained;
  if (diagnosed === 0) return undefined;
  if (w.explained === 0 || w.unexplained === 0) return w.explained === 0 ? 0 : 100;
  return Math.min(99, Math.max(1, Math.round((100 * w.explained) / diagnosed)));
}

/** `Nov 23 – 29, 2026`: the week's first and last day. The server's weeks are UTC weeks, whoever reads. */
export function weekText(w: Pick<Week, "starts_at" | "ends_at">, locale?: string): string {
  const from = Date.parse(w.starts_at);
  const to = Date.parse(w.ends_at);
  if (!Number.isFinite(from) || !Number.isFinite(to) || to <= from) return w.starts_at;
  return new Intl.DateTimeFormat(locale, { dateStyle: "medium", timeZone: "UTC" }).formatRange(from, to - 1);
}

/** A week's most frequent causes by name, and how many failures had another explained one. */
export function weekCauses(w: Pick<Week, "causes">): { shown: { cause: string; count: number }[]; others: number } {
  return {
    shown: w.causes.slice(0, CAUSES_SHOWN),
    others: w.causes.slice(CAUSES_SHOWN).reduce((sum, c) => sum + c.count, 0),
  };
}

/** How many weeks the page asks for, and an answer has when all of them are kept. */
export const WEEKS = 4;

/** For how many days history is kept, when that is too short for the weeks the page shows. */
export function cutAfterDays(c: Pick<Coverage, "weeks" | "kept_days">): number | undefined {
  const cut = c.weeks.length < WEEKS || c.weeks.some((w) => w.partly_kept);
  return cut ? (c.kept_days ?? undefined) : undefined;
}

/** Whether no query failed in any week of the answer. */
export const noFailures = (c: Pick<Coverage, "weeks">): boolean => c.weeks.every((w) => w.failures === 0);
