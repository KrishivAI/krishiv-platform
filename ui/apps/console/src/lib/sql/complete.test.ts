// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
import { describe, expect, it } from "vitest";
import { completionType, parseErrorRange } from "./model.ts";

const at = (line: number, column?: number) => ({ position: { line, column } });

describe("parseErrorRange", () => {
  it("underlines the word at the engine's 1-based line and column", () => {
    const text = "SELECT 1\nFORM t";
    expect(parseErrorRange(text, at(2, 1))).toEqual({ from: 9, to: 13 });
    expect(text.slice(9, 13)).toBe("FORM");
  });

  it("underlines one character where no word starts", () => {
    expect(parseErrorRange("SELECT (1", at(1, 8))).toEqual({ from: 7, to: 8 });
  });

  it("marks the last character when the column is at or past the line's end", () => {
    expect(parseErrorRange("SELECT", at(1, 7))).toEqual({ from: 5, to: 6 });
    expect(parseErrorRange("SELECT", at(1, 40))).toEqual({ from: 5, to: 6 });
  });

  it("marks a point on an empty line", () => {
    expect(parseErrorRange("SELECT 1\n", at(2, 1))).toEqual({ from: 9, to: 9 });
  });

  it("counts a character outside the BMP once (columns are characters, offsets UTF-16)", () => {
    const text = "SELECT '😀' FORM t";
    const r = parseErrorRange(text, at(1, 12));
    expect(r && text.slice(r.from, r.to)).toBe("FORM");
  });

  it("takes the line's start without a column", () => {
    expect(parseErrorRange("a\nbad x", at(2))).toEqual({ from: 2, to: 5 });
  });

  it("is null outside the text", () => {
    expect(parseErrorRange("SELECT 1", at(2, 1))).toBeNull();
    expect(parseErrorRange("SELECT 1", at(0, 1))).toBeNull();
  });
});

describe("completionType", () => {
  it("maps each kind to one of CodeMirror's types", () => {
    expect(completionType("column")).toBe("property");
    expect(completionType("table")).toBe("type");
    expect(completionType("schema")).toBe("namespace");
    expect(completionType("function")).toBe("function");
  });
});
