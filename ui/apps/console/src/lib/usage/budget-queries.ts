// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The budgets as the server has them, and how one stands. No words here, so the Settings overview reads them cheaply.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { usageKeys } from "./keys.ts";

type Schemas = components["schemas"];
export type Budget = Schemas["BudgetBody"];
export type BudgetStatus = Schemas["BudgetStatus"];
export type BudgetAlert = Schemas["BudgetAlert"];

/** Every budget the caller may see, by name. */
export const budgetsQuery = (ws: string) => ({
  queryKey: usageKeys.budgets(ws),
  queryFn: async () => {
    const items: Budget[] = [];
    let page_token: string | undefined;
    do {
      const query = { page_size: 1000, page_token };
      const page = body(await api.GET("/api/v1/w/{ws}/budgets", { params: { path: { ws }, query } }));
      items.push(...page.items);
      page_token = page.next_page_token ?? undefined;
    } while (page_token);
    return items;
  },
});

export const budgetStatusQuery = (ws: string, budget: string) => ({
  queryKey: usageKeys.budgetStatus(ws, budget),
  queryFn: async () =>
    body(await api.GET("/api/v1/w/{ws}/budgets/{budget}/status", { params: { path: { ws, budget } } })),
});

/** The budget that a month's use is shown against: the lowest one in core hours that counts everything. */
export const wholeBudget = (budgets: readonly Budget[] | undefined): Budget | undefined =>
  budgets
    ?.filter((b) => b.scope.kind === "workspace" && b.unit === "core_hours")
    .reduce<Budget | undefined>((low, b) => (low && low.amount <= b.amount ? low : b), undefined);

export type Standing = "over" | "heading" | "under" | "incomplete";

/** How the month stands. Nothing spent is known while a size has no cores or no rate. */
export function standing(b: Budget, s: BudgetStatus): Standing {
  if (s.state !== "ok" || s.spent == null) return "incomplete";
  if (s.spent >= b.amount) return "over";
  return s.forecast != null && s.forecast >= b.amount ? "heading" : "under";
}

/** Rounded down, so that 100 is only said once the amount is reached. Multiplied first: 29 / 100 * 100 is
 * 28.999…, which would say 28. */
export const percentOf = (spent: number, amount: number) => Math.max(0, Math.floor((spent * 100) / amount));
