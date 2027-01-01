// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The alert page's words: the condition in one sentence, the schedule, an observed number, why an evaluation failed.
import { minutesText } from "#lib/computes/model.ts";
import { durationText } from "#lib/format.ts";
import * as m from "#lib/i18n/gen/alerts-detail.ts";
import type { AlertDocument, Condition, OnNoData, Operator, Reduce } from "./document.ts";

/** A number as it was compared: all the digits a double holds for sure, and powers of ten past them. */
export function numberText(n: number, locale?: string): string {
  const notation = Math.abs(n) >= 1e15 || (n !== 0 && Math.abs(n) < 1e-6) ? "scientific" : "standard";
  return new Intl.NumberFormat(locale, { maximumSignificantDigits: 15, notation }).format(n);
}

const TEST: Readonly<Record<Operator, (v: { value: string }) => string>> = {
  gt: m.testGt,
  gte: m.testGte,
  lt: m.testLt,
  lte: m.testLte,
  eq: m.testEq,
  ne: m.testNe,
};
const WHEN: Readonly<Record<Reduce, (v: { column: string; test: string }) => string>> = {
  first: m.whenFirst,
  min: m.whenMin,
  max: m.whenMax,
  sum: m.whenSum,
  avg: m.whenAvg,
};

type Threshold = Extract<Condition, { type: "threshold" }>;
/** "is above 100" */
export const testText = (c: Threshold, locale?: string): string =>
  TEST[c.operator]({ value: numberText(c.threshold, locale) });

export function conditionText(c: Condition, locale?: string): string {
  if (c.type === "any_rows") return m.whenAnyRows();
  return WHEN[c.reduce]({ column: c.column, test: testText(c, locale) });
}

export const everyText = (minutes: number): string => m.every({ duration: minutesText(minutes, true) });

export function holdText(seconds: number, locale?: string): string {
  if (seconds === 0) return m.holdNone();
  const duration = seconds % 60 === 0 ? minutesText(seconds / 60, true) : durationText(seconds * 1000, locale);
  return m.holdFor({ duration });
}

const WITHOUT: Readonly<Record<OnNoData, () => string>> = {
  no_data: m.noDataStays,
  ok: m.noDataOk,
  triggered: m.noDataTriggered,
};
export const noDataText = (o: OnNoData): string => WITHOUT[o]();

const WHY: Readonly<Record<string, () => string>> = {
  KRISHIV_ALERT_COLUMN_NOT_FOUND: m.errColumnNotFound,
  KRISHIV_ALERT_COLUMN_NOT_NUMERIC: m.errColumnNotNumeric,
  KRISHIV_ALERT_RESULT_TOO_LARGE: m.errResultTooLarge,
  KRISHIV_ALERT_QUERY_INVALID: m.errQueryInvalid,
  KRISHIV_ALERT_RUN_AS_REFUSED: m.errRunAsRefused,
  KRISHIV_ALERT_TIMED_OUT: m.errTimedOut,
  KRISHIV_COMPUTE_NOT_FOUND: m.errComputeNotFound,
};
/** Why an evaluation ended in an error: in words when the class is one that alerts often end in, else the class itself. */
export const whyText = (errorClass: string): string => WHY[errorClass]?.() ?? errorClass;

/** The parameters an alert gives its query, `region = north, days = 7`. */
export const parametersText = (p: AlertDocument["parameters"]): string =>
  Object.entries(p)
    .map(([name, value]) => `${name} = ${value}`)
    .join(", ");
