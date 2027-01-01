// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { errorSpan, quickFix, tryDivide } from "./quick-fix.ts";

const failed = (start: number, stop: number, cls = "DIVIDE_BY_ZERO") => ({
  error: { class: cls, message: "m", position: { start, stop } },
});

describe("tryDivide", () => {
  it.each([
    ["1/0", "try_divide(1, 0)"],
    ["price / qty", "try_divide(price, qty)"],
    ["t.price::double / `my qty`", "try_divide(t.price::double, `my qty`)"],
    ["a * b / c", "try_divide(a * b, c)"],
    ["a / b / c", "try_divide(a / b, c)"],
    ["-a / -b", "try_divide(-a, -b)"],
    ["sum(a / b) / count(*)", "try_divide(sum(a / b), count(*))"],
    ["(a + b) / m['x/y']", "try_divide((a + b), m['x/y'])"],
    ["t.`a b` / 2", "try_divide(t.`a b`, 2)"],
    ["length('it''s') /\n  n", "try_divide(length('it''s'), n)"],
  ])("writes %s", (text, fixed) => expect(tryDivide(text)).toBe(fixed));

  it.each([
    "a % b",
    "a / b * c",
    "a / b + c",
    "a - b / c",
    "a DIV b",
    "CASE WHEN a THEN b ELSE c END / d",
    "a > b / c",
    "a / b -- note",
    "a /* x */ / b",
    "'it\\'s / x' / 2",
    "f(a / b",
    "'a / b",
    "a /",
    "/ b",
    "mod(a, b)",
    "",
  ])("leaves %s to the person", (text) => expect(tryDivide(text)).toBeNull());
});

describe("errorSpan", () => {
  it("counts the engine's bytes, its last one included", () => {
    const text = "SELECT 'é😀', 1/0";
    const start = new TextEncoder().encode("SELECT 'é😀', ").length;
    const span = errorSpan(failed(start, start + 2), text);
    expect(span && text.slice(span.from, span.to)).toBe("1/0");
  });
  it("is null outside the text, inside a character, and without a place", () => {
    expect(errorSpan(failed(7, 99), "SELECT 1/0")).toBeNull();
    expect(errorSpan(failed(9, 9), "SELECT 'é'")).toBeNull();
    expect(errorSpan({ error: { class: "X", message: "m" } }, "SELECT 1/0")).toBeNull();
  });
});

describe("quickFix", () => {
  it("is offered for a division by zero only", () => {
    expect(quickFix(failed(7, 9), "SELECT 1/0")).toEqual({ from: 7, to: 10, insert: "try_divide(1, 0)" });
    expect(quickFix(failed(7, 9, "ARITHMETIC_OVERFLOW"), "SELECT 1/0")).toBeNull();
    expect(quickFix(undefined, "SELECT 1/0")).toBeNull();
  });
});
