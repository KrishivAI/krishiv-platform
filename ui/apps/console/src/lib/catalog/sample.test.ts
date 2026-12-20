// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { cellText, sampleText } from "./sample.ts";

describe("sampleText", () => {
  it("reads the first 100 rows, each part quoted as needed", () => {
    expect(sampleText(["main", "sales", "orders"])).toBe("SELECT * FROM main.sales.orders LIMIT 100");
    expect(sampleText(["main", "sales", "order"])).toBe("SELECT * FROM main.sales.`order` LIMIT 100");
    expect(sampleText(["main", "sales", "daily totals"])).toBe("SELECT * FROM main.sales.`daily totals` LIMIT 100");
    expect(sampleText(["main", "a`b", "select"])).toBe("SELECT * FROM main.`a``b`.`select` LIMIT 100");
  });
});

describe("cellText", () => {
  it("keeps the engine's strings, marks NULL apart and writes nested values as JSON", () => {
    expect(cellText("9223372036854775807")).toBe("9223372036854775807");
    expect(cellText(null)).toBeNull();
    expect(cellText("null")).toBe("null");
    expect(cellText(false)).toBe("false");
    expect(cellText({ a: [1, 2] })).toBe('{"a":[1,2]}');
  });
});
