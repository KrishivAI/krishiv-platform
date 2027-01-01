// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import {
  amountOf,
  createOf,
  draftOf,
  mayStop,
  nameFor,
  patchOf,
  problems,
  refusal,
  thresholdsOf,
} from "./budget-form.ts";
import type { Budget } from "./budget-queries.ts";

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
    expect(Object.keys(problems({ ...draftOf(), thresholds: "0" }, true)).sort()).toEqual([
      "amount",
      "name",
      "thresholds",
    ]);
    const tag = { ...draftOf(), name: "x", amount: "5", scope: "tag:cost_center", tagValue: " " };
    expect(Object.keys(problems(tag, true))).toEqual(["value"]);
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
    expect(patchOf(draft, "workspace")).toEqual(patch);
    expect(createOf(draft, "All")).toEqual({ ...patch, scope: { kind: "workspace" }, unit: "core_hours" });
    const tag = { ...draft, scope: "tag:cost_center", tagValue: " cc-7 ", unit: "cost" as const };
    expect(createOf(tag, "x")).toMatchObject({
      scope: { kind: "tag", key: "cost_center", value: "cc-7" },
      unit: "cost",
    });
  });
  it("starts a change from the budget, so saving it untouched changes nothing", () => {
    const { name, amount, thresholds, forecast, anomaly } = budget();
    expect(patchOf(draftOf(budget()), "workspace")).toEqual({
      name,
      amount,
      thresholds,
      forecast,
      anomaly,
      on_exceeded: "alert",
    });
  });
  it("asks to stop queries only for a scope that can, and says nothing of it for another", () => {
    const stops = draftOf(budget({ on_exceeded: "cancel_queries" }));
    expect(stops.stops).toBe(true);
    expect(patchOf(stops, "workspace").on_exceeded).toBe("cancel_queries");
    expect(createOf({ ...stops, scope: "compute:cmp_a" }, "x").on_exceeded).toBe("cancel_queries");
    for (const kind of ["team", "tag", "job"] as const) {
      expect(mayStop(kind)).toBe(false);
      expect(patchOf(stops, kind)).not.toHaveProperty("on_exceeded");
    }
  });
});

describe("a new budget's name", () => {
  it("is what it counts, with a tag's value, cut to what the server takes", () => {
    expect(nameFor(draftOf(), "acme")).toBe("acme");
    expect(nameFor({ ...draftOf(), scope: "tag:project", tagValue: " nightly " }, "project")).toBe("project = nightly");
    expect([...nameFor(draftOf(), "😀".repeat(200))]).toHaveLength(128);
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
      "Core hours a month: Too large.",
    );
    expect(refusal(error(400, [{ field: "scope.id", problem: "Unknown." }]), "a")?.text).toBe("For: Unknown.");
    expect(refusal(error(400, [{ field: "owner", problem: "Unknown." }]), "a")?.text).toBe("owner: Unknown.");
    expect(refusal(error(400, [{ problem: "Too many." }]), "a")?.text).toBe("Too many.");
    expect(refusal(error(400), "a")?.text).toBe("refused");
  });
  it("leaves any other failure to the page", () => {
    expect(refusal(error(503), "a")).toBeUndefined();
    expect(refusal(new Error("offline"), "a")).toBeUndefined();
  });
});
