// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { activityTabs, runsSearch } from "./tabs.ts";

const ALL = new Set(["queries", "jobs", "alerts", "monitoring"]);

describe("activityTabs", () => {
  it("shows the tabs whose area the report names, in the page's order", () => {
    expect(activityTabs(["monitoring", "jobs", "queries", "alerts"], undefined, ALL)).toEqual([
      "queries",
      "runs",
      "alerts",
      "health",
    ]);
    expect(activityTabs(["alerts"], undefined, ALL)).toEqual(["alerts"]);
  });

  it("leaves a tab out whose page this console build does not have", () => {
    expect(activityTabs(["queries", "jobs"], undefined, new Set(["queries"]))).toEqual(["queries"]);
  });

  it("keeps the open page's tab, also before the report has arrived", () => {
    expect(activityTabs(undefined, "health", ALL)).toEqual(["health"]);
    expect(activityTabs(["queries"], "runs", new Set(["queries"]))).toEqual(["queries", "runs"]);
  });

  it("is empty without any right", () => {
    expect(activityTabs([], undefined, ALL)).toEqual([]);
  });
});

describe("runsSearch", () => {
  it("names only the filters that are on", () => {
    expect(runsSearch({})).toBe("");
    expect(runsSearch({ state: "failed" })).toBe("?state=failed");
    expect(runsSearch({ state: "failed", trigger: "manual" })).toBe("?state=failed&trigger=manual");
  });
});
