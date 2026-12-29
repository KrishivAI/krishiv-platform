// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import {
  alertText,
  amountOf,
  createOf,
  draftOf,
  mayStop,
  patchOf,
  percentOf,
  problems,
  refusal,
  scopeText,
  spentText,
  standing,
  thresholdsOf,
  type Budget,
  type BudgetStatus,
} from "./budgets.ts";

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

describe("what the form takes", () => {
  it("reads thresholds in any order, and refuses what the server would", () => {
    expect(thresholdsOf("100, 50 80%")).toEqual([50, 80, 100]);
    for (const bad of ["", "0", "1001", "50, 50", "1,2,3,4,5,6", "5.5", "-5", "half"])
      expect(thresholdsOf(bad), bad).toBeUndefined();
  });
  it("reads a whole amount only", () => {
    expect(amountOf(" 5000000000 ")).toBe(5_000_000_000);
    for (const bad of ["", "0", "5000000001", "1.5", "1,000", "1e3"]) expect(amountOf(bad), bad).toBeUndefined();
  });
  it("names each field that is wrong", () => {
    expect(Object.keys(problems({ ...draftOf(), kind: "team", thresholds: "0" }, true)).sort()).toEqual([
      "amount",
      "name",
      "scope",
      "thresholds",
    ]);
    const tag = { ...draftOf(), name: "x", amount: "5", kind: "tag" as const, tagKey: "cost_center", tagValue: " " };
    expect(Object.keys(problems(tag, true))).toEqual(["scope"]);
    expect(problems({ ...tag, tagValue: "cc-7" }, true)).toEqual({});
  });
  it("counts a name's characters, not its code units", () => {
    const draft = (name: string) => ({ ...draftOf(), name, amount: "5" });
    expect(problems(draft("😀".repeat(128)), true)).toEqual({});
    expect(problems(draft("a".repeat(129)), true).name).toBeTruthy();
  });
});

describe("what is sent", () => {
  it("has the scope and unit only for a new budget, and no scope id for the workspace", () => {
    const draft = { ...draftOf(), name: " All ", amount: "20", thresholds: "90", forecast: false };
    const patch = { name: "All", amount: 20, thresholds: [90], forecast: false, anomaly: true, on_exceeded: "alert" };
    expect(patchOf(draft)).toEqual(patch);
    expect(createOf(draft)).toEqual({ ...patch, scope: { kind: "workspace" }, unit: "core_hours" });
    const tag = { ...draft, kind: "tag" as const, tagKey: "cost_center", tagValue: " cc-7 ", unit: "cost" as const };
    expect(createOf(tag)).toMatchObject({ scope: { kind: "tag", key: "cost_center", value: "cc-7" }, unit: "cost" });
  });
  it("starts a change from the budget, so saving it untouched changes nothing", () => {
    const { name, amount, thresholds, forecast, anomaly } = budget();
    expect(patchOf(draftOf(budget()))).toEqual({ name, amount, thresholds, forecast, anomaly, on_exceeded: "alert" });
  });
  it("asks to stop queries only for a scope that can, and says nothing of it for another", () => {
    const stops = { ...draftOf(budget({ on_exceeded: "cancel_queries" })), compute: "cmp_a" };
    expect(stops.stops).toBe(true);
    expect(patchOf(stops, "workspace").on_exceeded).toBe("cancel_queries");
    expect(createOf({ ...stops, kind: "compute" }).on_exceeded).toBe("cancel_queries");
    for (const kind of ["team", "tag", "job"] as const) {
      expect(mayStop(kind)).toBe(false);
      expect(patchOf(stops, kind)).not.toHaveProperty("on_exceeded");
    }
  });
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

describe("a refused save", () => {
  const error = (status: number, details?: unknown) =>
    new ApiError(status, { code: "x", message: "refused", support_id: "s", details } as never);
  it("offers the current values only when the budget changed", () => {
    expect(refusal(error(412), "a")?.stale).toBe(true);
    expect(refusal(error(409), "Analytics")).toMatchObject({
      stale: false,
      text: expect.stringContaining("Analytics"),
    });
    expect(refusal(error(403), "a")?.stale).toBe(false);
  });
  it("says what the server found wrong, or its message when it names nothing", () => {
    expect(refusal(error(400, [{ field: "amount", problem: "Too large." }]), "a")?.text).toBe(
      "Amount for a month: Too large.",
    );
    expect(refusal(error(400, [{ field: "scope.id", problem: "Unknown." }]), "a")?.text).toBe(
      "What it counts: Unknown.",
    );
    expect(refusal(error(400, [{ field: "owner", problem: "Unknown." }]), "a")?.text).toBe("owner: Unknown.");
    expect(refusal(error(400, [{ problem: "Too many." }]), "a")?.text).toBe("Too many.");
    expect(refusal(error(400), "a")?.text).toBe("refused");
  });
  it("leaves any other failure to the page", () => {
    expect(refusal(error(503), "a")).toBeUndefined();
    expect(refusal(new Error("offline"), "a")).toBeUndefined();
  });
});
