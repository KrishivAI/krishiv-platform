// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Usage page's query keys, on their own so that no other page loads them.
export const usageKeys = {
  usage: (ws: string, view: object) => ["w", ws, "usage", view] as const,
  forecast: (ws: string) => ["w", ws, "usage-forecast"] as const,
  costTags: () => ["org", "cost-tags"] as const,
  budgets: (ws: string) => ["w", ws, "budgets"] as const,
  budgetStatus: (ws: string, budget: string) => ["w", ws, "budgets", budget, "status"] as const,
  budgetStatuses: (ws: string, budgets: string[]) => ["w", ws, "budgets", "statuses", budgets] as const,
};
