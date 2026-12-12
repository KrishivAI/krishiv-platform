// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
import { describe, expect, it } from "vitest";
import { qualified, quotePart } from "./names.ts";

describe("catalog names as SQL", () => {
  it("leaves plain identifiers bare", () => {
    expect(quotePart("orders_1gb")).toBe("orders_1gb");
    expect(qualified("samples", "fleet", "readings")).toBe("samples.fleet.readings");
  });
  it("quotes dots, spaces, a leading digit, non-ASCII and the empty name", () => {
    expect(quotePart("a.b")).toBe("`a.b`");
    expect(quotePart("my table")).toBe("`my table`");
    expect(quotePart("1gb")).toBe("`1gb`");
    // A column named true would otherwise be the Boolean literal; every case is quoted.
    expect(quotePart("true")).toBe("`true`");
    expect(quotePart("True")).toBe("`True`");
    expect(quotePart("FALSE")).toBe("`FALSE`");
    expect(quotePart("null")).toBe("`null`");
    expect(quotePart("Straße")).toBe("`Straße`");
    expect(quotePart("")).toBe("``");
  });
  it("doubles a back quote inside", () => {
    expect(quotePart("a`b")).toBe("`a``b`");
    expect(qualified("c", "x`", "t")).toBe("c.`x```.t");
  });
  it("quotes Spark's reserved and strict words in any case, not other keywords", () => {
    expect(quotePart("order")).toBe("`order`");
    expect(quotePart("Select")).toBe("`Select`");
    expect(quotePart("semi")).toBe("`semi`");
    expect(qualified("main", "user", "table")).toBe("main.`user`.`table`");
    expect(quotePart("limit")).toBe("limit");
    expect(quotePart("orders")).toBe("orders");
  });
});
