// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, test } from "vitest";
import { defaultOther, pairSearch } from "./pair.ts";

describe("the run to compare with", () => {
  const runs = [
    { id: "5", state: "failed" },
    { id: "4", state: "failed" },
    { id: "3", state: "succeeded" },
    { id: "2", state: "cancelled" },
  ];
  test("the last one before it that succeeded, else the one before", () => {
    expect(defaultOther(runs, "5")).toBe("3");
    expect(defaultOther(runs, "3")).toBe("2");
  });
  test("none for the oldest run or one that is not listed", () => {
    expect(defaultOther(runs, "2")).toBeUndefined();
    expect(defaultOther(runs, "9")).toBeUndefined();
  });
  test("the address leaves out a side that is not chosen", () => {
    expect(pairSearch("run_1", "run_2")).toBe("?a=run_1&b=run_2");
    expect(pairSearch(undefined, "run_2")).toBe("?b=run_2");
    expect(pairSearch(undefined, undefined)).toBe("");
  });
});
