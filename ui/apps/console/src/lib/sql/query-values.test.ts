// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { QueryValues } from "./query-values.svelte.ts";

const p = (name: string, type: string, value: string | null = null) => ({ name, type, default: value });

describe("QueryValues", () => {
  it("reads a parameter only where the text is code", () => {
    const v = new QueryValues([p("a", "string"), p("b", "string"), p("ab", "string")]);
    const names = (sql: string) => v.used(sql).map((u) => u.name);
    expect(names("SELECT :a, ':b' -- :ab")).toEqual(["a"]);
    expect(names("SELECT x::a, v:b, :ab")).toEqual(["ab"]);
  });

  it("asks for what has neither a value nor a default, and for one of another type", () => {
    const v = new QueryValues([p("region", "string", "EU"), p("days", "long"), p("unread", "long")]);
    const sql = "SELECT :region, :days";
    expect(v.missing(sql)).toBe("days");
    expect(v.asked).toBe(true);
    v.typed.days = "seven";
    expect(v.missing(sql)).toBe("days");
    v.typed.days = " 7 ";
    expect(v.missing(sql)).toBeUndefined();
    expect(v.asked).toBe(false);
    v.typed.region = "";
    expect(v.missing(sql)).toBeUndefined();
    expect(v.bound(sql).region).toEqual({ value: "", type: "STRING" });
  });

  it("binds each value with its type; a large whole number keeps its digits", () => {
    const v = new QueryValues([
      p("s", "string", "x"),
      p("l", "long", "9223372036854775807"),
      p("d", "double", "0.5"),
      p("b", "boolean", "false"),
      p("day", "date", "2026-11-28"),
      p("at", "timestamp", "2026-11-28T06:30:00Z"),
    ]);
    const sql = "SELECT :s, :l, :d, :b, :day, :at";
    expect(v.missing(sql)).toBeUndefined();
    expect(v.bound(sql)).toEqual({
      s: { value: "x", type: "STRING" },
      l: { value: "9223372036854775807", type: "BIGINT" },
      d: { value: 0.5, type: "DOUBLE" },
      b: { value: false, type: "BOOLEAN" },
      day: { value: "2026-11-28", type: "DATE" },
      at: { value: "2026-11-28T06:30:00Z", type: "TIMESTAMP" },
    });
  });

  it("makes each type in a job's text, which binds text only", () => {
    const v = new QueryValues([p("region", "string", "EU"), p("days", "long", "7")]);
    expect(v.forJob("SELECT ':days', :days + 1 FROM t WHERE r = :region AND d > :days")).toEqual({
      sql: "SELECT ':days', CAST(:days AS BIGINT) + 1 FROM t WHERE r = :region AND d > CAST(:days AS BIGINT)",
      parameters: [
        { name: "region", value: "EU" },
        { name: "days", value: "7" },
      ],
    });
  });

  it("declares the read ones for a query saved from the text", () => {
    const v = new QueryValues([p("region", "string", "EU"), p("days", "long"), p("unread", "long")]);
    expect(v.declared("SELECT :region, :days")).toEqual([
      { name: "region", type: "string", default: "EU" },
      { name: "days", type: "long" },
    ]);
  });

  it("keeps the values of another text; its own come first for the same name", () => {
    const old = new QueryValues([p("region", "string"), p("days", "long")], { region: "US", days: "3" });
    const both = new QueryValues([p("region", "string")], { region: "EU" }).with(old);
    expect(both.parameters.map((q) => q.name)).toEqual(["days", "region"]);
    expect(both.typed).toEqual({ region: "EU", days: "3" });
  });
});
