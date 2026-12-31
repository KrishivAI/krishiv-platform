// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { isOneOf, shapeOf } from "./statement-shape";

describe("shapeOf", () => {
  // The right side is what the engine's `mask_literals` makes of the left one.
  it.each([
    ["-- late ones\nSELECT a.b, 'x' FROM t1 WHERE n > 10.5", "SELECT a . b , ? FROM t1 WHERE n > ?"],
    [`SELECT "it's" /* 'a' */ , 'say \\' 5' LIMIT 7`, "SELECT ? , ? LIMIT ?"],
    [String.raw`SELECT r'a\', b, R"c\" FROM t`, "SELECT ? , b , ? FROM t"],
    ["SELECT $q$it's -- 1$q$, 1e-5, 2L, .5, 3bd", "SELECT ? , ? , ? , ? , ?"],
    ["SELECT `a 1's` FROM t_2 WHERE d >= :time_from", "SELECT `a 1's` FROM t_2 WHERE d >= : time_from"],
    ["SELECT /*+ BROADCAST(t) */ x'1F' FROM t", "SELECT /*+ BROADCAST ( t ) */ x ? FROM t"],
    ["SELECT 'it''s' AS x", "SELECT ? AS x"],
    ["SELECT 'no end", "SELECT ?"],
    ["SELECT /* a /* b */ 'c' */ 1", "SELECT ?"],
  ])("makes one shape of %j and its masked text", (sql, masked) => {
    expect(shapeOf(sql)).toBe(shapeOf(masked));
    expect(shapeOf(masked)).toBe(masked.replaceAll(" ", ""));
  });
  it("keeps other statements apart", () => {
    expect(shapeOf("SELECT a1 FROM t")).not.toBe(shapeOf("SELECT a2 FROM t"));
    expect(shapeOf("SELECT `1` FROM t")).not.toBe(shapeOf("SELECT 1 FROM t"));
  });
});

describe("isOneOf", () => {
  it("knows a long statement by the start the history kept", () => {
    const columns = Array.from({ length: 900 }, (_, i) => `column_${i}`);
    const shapes = new Set([shapeOf(`SELECT ${columns.join(", ")} FROM t`)]);
    const kept = `SELECT ${columns.join(" , ")} FROM t`.slice(0, 4096);
    expect(isOneOf(kept, shapes)).toBe(true);
    expect(isOneOf(kept.replace("column_7 ", "other "), shapes)).toBe(false);
    expect(isOneOf("SELECT column_0", shapes)).toBe(false);
  });
});
