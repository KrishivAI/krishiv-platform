// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, test } from "vitest";
import { fieldOf, lineDiff, valueLines } from "./diff.ts";

test("the fields of a definition", () => {
  expect(fieldOf("tasks.load.statements")).toEqual({ kind: "task", task: "load", part: "statements" });
  expect(fieldOf("tasks.load")).toEqual({ kind: "task", task: "load" });
  expect(fieldOf("parameters.run.date")).toEqual({ kind: "parameter", name: "run.date" });
  expect(fieldOf("compute")).toEqual({ kind: "job", name: "compute" });
});

describe("the diff", () => {
  test("a value as lines", () => {
    expect(valueLines(undefined)).toEqual([]);
    expect(valueLines(["SELECT 1\nFROM t", "SELECT 2"])).toEqual(["SELECT 1", "FROM t", "SELECT 2"]);
    expect(valueLines(3)).toEqual(["3"]);
    expect(valueLines([{ kind: "cron" }])).toEqual(["[", "  {", '    "kind": "cron"', "  }", "]"]);
  });
  const text = (a: string, b: string) =>
    lineDiff(a.split(""), b.split(""))
      .map((l) => ({ ctx: " ", del: "-", add: "+", gap: "" })[l.kind] + l.text)
      .join("|");
  test("one changed line keeps its neighbours", () => {
    expect(text("abc", "axc")).toBe(" a|-b|+x| c");
  });
  test("more than three equal lines away are folded", () => {
    expect(text("abcdeXfghij", "abcdeYfghij")).toBe("…| c| d| e|-X|+Y| f| g| h|…");
  });
  test("two changes apart, an insert at the end, a removal of all", () => {
    expect(text("abcd", "xbcy")).toBe("-a|+x| b| c|-d|+y");
    expect(text("ab", "abc")).toBe(" a| b|+c");
    expect(lineDiff(["a"], [])).toEqual([{ kind: "del", text: "a" }]);
    expect(lineDiff([], [])).toEqual([]);
  });
  test("a very large change shows whole, old then new", () => {
    const lines = (p: string) => Array.from({ length: 1_100 }, (_, i) => `${p}${i}`);
    const d = lineDiff(lines("a"), lines("b"));
    expect(d).toHaveLength(2_200);
    expect(d[1_099]?.kind).toBe("del");
    expect(d[1_100]?.kind).toBe("add");
  });
});
