// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the settings overview says about a page in one line. Only what is wrong has a tone.
import * as m from "#lib/i18n/gen/settings-overview.ts";
import { locale } from "#lib/i18n/runtime.svelte.ts";
import type { Overview } from "#lib/org/overview.ts";
import type { Line } from "#lib/settings/computes-line.ts";
import type { Budget } from "#lib/usage/budget-queries.ts";
import { amountText, spentText } from "#lib/usage/budgets.ts";

/** A page's id to its line; none while it is not read. */
export type Lines = Partial<Record<string, Line | undefined>>;

/** What the month used so far, of a budget where there is one. Months are the server's, in UTC. Nothing where the
 * server cannot say it: a size without cores or a rate. */
export function usageLine(
  used: number | null | undefined,
  now: number,
  nf: Intl.NumberFormat,
  budget?: Pick<Budget, "unit" | "amount">,
): Line | undefined {
  if (used == null) return undefined;
  const month = new Intl.DateTimeFormat(locale(), { month: "long", timeZone: "UTC" }).format(now);
  if (!budget) return { text: m.monthUsed({ used: spentText(Math.floor(used), "core_hours", nf), month }) };
  const amount = amountText(budget.amount, budget.unit, nf);
  const text = m.budgetUsed({ used: nf.format(used), amount, month });
  return used >= budget.amount ? { text, tone: "warn" } : { text };
}

export function systemLine(state: NonNullable<Overview["system"]>["state"] | undefined): Line | undefined {
  switch (state) {
    case "ok":
      return { text: m.systemOk() };
    case "attention":
      return { text: m.systemAttention(), tone: "warn" };
    case "failing":
      return { text: m.systemFailing(), tone: "err" };
    case "unavailable":
      return { text: m.systemUnavailable(), tone: "warn" };
    default:
      return undefined; // not reported, or a state this console does not know yet
  }
}
