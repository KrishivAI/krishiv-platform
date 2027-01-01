// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { percentOf, standing, wholeBudget, type Budget, type BudgetStatus } from "./budget-queries.ts";
import { alertText, scopeText, spentText } from "./budgets.ts";

const budget = (over: Partial<Budget> = {}): Budget => ({
  id: "bud_1",
  name: "Analytics",
  scope: { kind: "team", id: "team_a" },
  scope_name: "analytics",
  scope_state: "active",
  unit: "core_hours",
  amount: 1000,
  thresholds: [50, 100],
  forecast: true,
  anomaly: false,
  on_exceeded: "alert",
  include_jobs: false,
  destination_ids: [],
  created_at: "2026-11-01T00:00:00Z",
  version: 3,
  ...over,
});
const status = (over: Partial<BudgetStatus> = {}): BudgetStatus => ({
  budget_id: "bud_1",
  month: "2026-11",
  state: "ok",
  stopping_since: null,
  cancelled: 0,
  failed: 0,
  not_cancellable: 0,
  last_cancel_at: null,
  without_statement: 0,
  no_progress: [],
  spent: 400,
  cores_missing_sizes: [],
  cost_missing_sizes: [],
  alerts: [],
  ...over,
});

describe("a budget's standing", () => {
  it("is over once the amount is reached, and heading there when the forecast reaches it", () => {
    expect(standing(budget(), status({ spent: 1000 }))).toBe("over");
    expect(standing(budget(), status({ spent: 999, forecast: 1000 }))).toBe("heading");
    expect(standing(budget(), status({ forecast: 999 }))).toBe("under");
    expect(standing(budget(), status({ forecast: undefined }))).toBe("under");
  });
  it("is not known without a sum, whatever the rest says", () => {
    expect(standing(budget(), status({ state: "incomplete", spent: undefined, forecast: 5000 }))).toBe("incomplete");
  });
  it("says 100 percent only when the amount is reached, and never less than 0", () => {
    expect(percentOf(999, 1000)).toBe(99);
    expect(percentOf(1000, 1000)).toBe(100);
    expect(percentOf(-3, 1000)).toBe(0);
    // 29 / 100 * 100 is 28.999… in floating point.
    expect(percentOf(29, 100)).toBe(29);
  });
});

describe("the words", () => {
  const day = new Intl.DateTimeFormat("en", { dateStyle: "medium", timeZone: "UTC" });
  it("name the scope, by its id once it has no name", () => {
    expect(scopeText(budget())).toContain("analytics");
    expect(scopeText(budget({ scope_name: undefined }))).toContain("team_a");
    expect(scopeText(budget({ scope: { kind: "tag", key: "cost_center", value: "cc-7" } }))).toMatch(
      /cost_center.*cc-7/,
    );
  });
  it("say less than 1 for a spent of 0, which the server rounded down", () => {
    const nf = new Intl.NumberFormat("en");
    expect(spentText(0, "core_hours", nf)).toBe("Less than 1 core hour");
    expect(spentText(0, "cost", nf)).toBe("Less than 1 (cost)");
    expect(spentText(1200, "core_hours", nf)).toBe("1,200 core hours");
  });
  it("name an alert, and one of a kind this page does not know as it is", () => {
    const alert = { month: "2026-11", sent: false, at: "2026-11-20T00:00:00Z" };
    expect(alertText({ ...alert, kind: "threshold", threshold: 80 }, day)).toContain("80");
    expect(alertText({ ...alert, kind: "anomaly", day: "2026-11-19" }, day)).toContain("Nov 19, 2026");
    expect(alertText({ ...alert, kind: "later" as "threshold" }, day)).toBe("later");
  });
});

describe("the budget of everything", () => {
  it("is the one in core hours for the whole, not one of a team or in cost", () => {
    const all = budget({ id: "bud_all", scope: { kind: "workspace" } });
    const cost = budget({ id: "bud_cost", scope: { kind: "workspace" }, unit: "cost" });
    expect(wholeBudget([budget(), cost, all])?.id).toBe("bud_all");
    expect(wholeBudget([budget()])).toBeUndefined();
    expect(wholeBudget(undefined)).toBeUndefined();
  });
});
