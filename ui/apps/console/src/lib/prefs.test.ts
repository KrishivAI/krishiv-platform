// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { dashboardRuns, rememberDashboardRuns } from "./prefs";

describe("dashboardRuns", () => {
  const held = new Map<string, string>();
  beforeEach(() => {
    held.clear();
    vi.stubGlobal("localStorage", {
      getItem: (key: string) => held.get(key) ?? null,
      setItem: (key: string, value: string) => held.set(key, value),
    });
  });
  afterEach(() => vi.unstubAllGlobals());

  it("has the newest ones, each once", () => {
    expect(dashboardRuns().size).toBe(0);
    rememberDashboardRuns(["a", "b"]);
    rememberDashboardRuns(["b", "c"]);
    expect([...dashboardRuns()]).toEqual(["a", "b", "c"]);
    rememberDashboardRuns(Array.from({ length: 499 }, (_, i) => `n${i}`));
    expect(dashboardRuns().size).toBe(500);
    expect(dashboardRuns().has("b")).toBe(false);
    expect(dashboardRuns().has("c")).toBe(true);
  });
  it("is empty where nothing can be stored", () => {
    vi.stubGlobal("localStorage", undefined);
    rememberDashboardRuns(["a"]);
    expect(dashboardRuns().size).toBe(0);
  });
});
