// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { linesOf, pairOf, stepsOf } from "./model.ts";

describe("pairOf", () => {
  it("compares a version with the one before it, or with the newest", () => {
    expect(pairOf(3, 5, "before")).toEqual({ from: 2, to: 3 });
    expect(pairOf(3, 5, "newest")).toEqual({ from: 3, to: 5 });
  });
  it("has nothing for the first version's past or the newest's future", () => {
    expect(pairOf(1, 5, "before")).toBeNull();
    expect(pairOf(5, 5, "newest")).toBeNull();
  });
});

it("stepsOf splits a path at its slashes", () => {
  expect(stepsOf("/panels/revenue/source/sql")).toEqual(["panels", "revenue", "source", "sql"]);
});

describe("linesOf", () => {
  it("shows a short value as the old line and the new one", () => {
    expect(linesOf({ path: "/title", kind: "changed", before: "A" as never, after: "B" as never })).toEqual([
      { kind: "del", text: "A" },
      { kind: "add", text: "B" },
    ]);
  });
  it("shows false and 0, which are values", () => {
    expect(linesOf({ path: "/n", kind: "changed", before: 0 as never, after: false as never })).toEqual([
      { kind: "del", text: "0" },
      { kind: "add", text: "false" },
    ]);
  });
  it("keeps the server's lines, with a gap where it left some out", () => {
    const lines = linesOf({
      path: "/sql",
      kind: "changed",
      lines: [
        { kind: "same", before: 4, after: 4, text: "a" },
        { kind: "removed", before: 5, text: "b" },
        { kind: "added", after: 5, text: "c" },
        { kind: "same", before: 6, after: 6, text: "d" },
        { kind: "same", before: 20, after: 20, text: "e" },
      ],
    });
    expect(lines.map((l) => l.kind)).toEqual(["gap", "ctx", "del", "add", "ctx", "gap", "ctx"]);
  });
});
