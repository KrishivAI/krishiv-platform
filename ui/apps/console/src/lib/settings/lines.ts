// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the settings overview says about a page in one line. Only what is wrong has a tone.
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/settings-overview.ts";
import { locale } from "#lib/i18n/runtime.svelte.ts";
import type { Overview } from "#lib/org/overview.ts";
import { amountText, type Budget, spentText } from "#lib/usage/budgets.ts";

type ComputeState = components["schemas"]["ComputeState"];

export interface Line {
  readonly text: string;
  readonly tone?: "err" | "warn";
}

/** A page's id to its line; none while it is not read. */
export type Lines = Partial<Record<string, Line | undefined>>;

/** The parts that say something, as one list: "3 people, 1 asks for access". */
export const joined = (parts: readonly string[]): string =>
  new Intl.ListFormat(locale(), { type: "unit", style: "short" }).format(parts.filter(Boolean));

/** How many computes run, stand still, start or do not work; a state this console does not know is not counted. */
export function computesLine(all: readonly { state: ComputeState }[], nf: Intl.NumberFormat): Line {
  if (all.length === 0) return { text: m.computesNone() };
  const count = (...states: ComputeState[]) => all.filter((c) => states.includes(c.state)).length;
  const broken = count("failed", "failed_restarting", "unreachable");
  const said = (n: number, text: (values: { n: string }) => string) => (n > 0 ? text({ n: nf.format(n) }) : "");
  return {
    text: joined([
      said(broken, m.notWorking),
      said(count("running"), m.runningCount),
      said(count("starting", "queued", "upgrading"), m.starting),
      said(count("stopped", "stopping"), m.stopped),
    ]),
    ...(broken > 0 && { tone: "err" as const }),
  };
}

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
