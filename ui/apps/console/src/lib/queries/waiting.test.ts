// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, test } from "vitest";
import { NO_KEYS, splitNew, withKeys } from "./waiting.ts";

const rows = (...keys: string[]) => keys.map((key) => ({ key }));
const split = (all: string[], known: string[]) => {
  const { shown, waiting } = splitNew(rows(...all), new Set(known));
  return [shown.map((r) => r.key).join(""), waiting.map((r) => r.key).join("")];
};

describe("rows that arrive while a list is read again", () => {
  test("a list that showed nothing shows all of it", () => {
    expect(split(["a", "b"], [])).toEqual(["ab", ""]);
    expect(split([], ["a"])).toEqual(["", ""]);
  });
  test("a row above or between the known ones waits", () => {
    expect(split(["n", "a", "b"], ["a", "b"])).toEqual(["ab", "n"]);
    expect(split(["a", "n", "b"], ["a", "b"])).toEqual(["ab", "n"]);
  });
  test("a further page pushes nothing, so it shows", () => {
    expect(split(["a", "b", "c", "d"], ["a", "b"])).toEqual(["abcd", ""]);
  });
  test("none of the known rows is left: nothing moves, all show", () => {
    expect(split(["n", "o"], ["a", "b"])).toEqual(["no", ""]);
  });
  test("shown rows join the known ones, and nothing changes when they were known", () => {
    const known = withKeys(NO_KEYS, rows("a", "b"));
    expect([...known]).toEqual(["a", "b"]);
    expect(withKeys(known, rows("b"))).toBe(known);
  });
});
