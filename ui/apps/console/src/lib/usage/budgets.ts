// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The words of a budget. A budget alerts, and may stop running queries some minutes after it is used up, so nothing here
// calls it a limit.
import * as m from "#lib/i18n/gen/budgets.ts";
import type { Budget, BudgetAlert, BudgetStatus } from "./budget-queries.ts";

/** What a budget counts, in words. */
export function scopeText(b: Budget): string {
  const s = b.scope;
  if (s.kind === "workspace") return m.scopeWorkspace();
  if (s.kind === "tag") return m.scopeTagIs({ key: s.key, value: s.value });
  const name = b.scope_name ?? s.id;
  if (s.kind === "team") return m.scopeTeamIs({ name });
  if (s.kind === "compute") return m.scopeComputeIs({ name });
  return m.scopeJobIs({ name });
}

/** An amount in its unit. The server sends no currency, so a cost is a plain number. */
export function amountText(value: number, unit: string, nf: Intl.NumberFormat): string {
  return unit === "cost" ? m.costAmount({ n: nf.format(value) }) : m.coreHoursAmount({ n: nf.format(value) });
}

/** What is spent. The server rounds it down to a whole number, so a zero is anything below one. */
export function spentText(value: number, unit: string, nf: Intl.NumberFormat): string {
  if (value > 0) return amountText(value, unit, nf);
  return unit === "cost" ? m.underOneCost() : m.underOneHour();
}

/** What a month may use. */
export const aMonth = (b: Budget, nf: Intl.NumberFormat): string =>
  b.unit === "cost" ? m.costMonth({ n: nf.format(b.amount) }) : m.hoursMonth({ n: nf.format(b.amount) });

/** An alert in words; a kind newer than this page is named as it is. */
export function alertText(a: BudgetAlert, day: Intl.DateTimeFormat): string {
  if (a.kind === "threshold") return m.alertThreshold({ percent: String(a.threshold ?? "") });
  if (a.kind === "forecast") return m.alertForecast();
  if (a.kind === "anomaly") return a.day ? m.alertAnomalyOn({ day: day.format(new Date(a.day)) }) : m.alertAnomaly();
  if (a.kind === "incomplete") return m.alertIncomplete();
  return a.kind;
}

/** The name of what a budget counts, as a new budget is named after it; undefined for everything. */
export function scopeName(b: Budget): string | undefined {
  const s = b.scope;
  if (s.kind === "workspace") return undefined;
  return s.kind === "tag" ? `${s.key} = ${s.value}` : (b.scope_name ?? s.id);
}

/** Why what is used cannot be said. */
export function incompleteText(s: BudgetStatus, list: Intl.ListFormat): string {
  if (s.cores_missing_sizes.length > 0) return m.noCores({ sizes: list.format(s.cores_missing_sizes) });
  if (s.cost_missing_sizes.length > 0) return m.noRates({ sizes: list.format(s.cost_missing_sizes) });
  return m.unknownWhy();
}
