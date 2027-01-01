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

  it("does not take the field of a variant for a parameter, however the variant is written", () => {
    const v = new QueryValues([p("amount", "long", "5")]);
    for (const field of ["`v`:amount", "f(x):amount", "v[0]:amount", "f(x) :amount", '"v":amount'])
      expect(v.used(`SELECT ${field}`), field).toEqual([]);
    for (const read of ["SELECT `v`:amount, :amount", "SELECT v WHERE :amount > 1", "SELECT (:amount)"])
      expect(v.used(read), read).toHaveLength(1);
    expect(v.forJob("SELECT `v`:amount, :amount").sql).toBe("SELECT `v`:amount, CAST(:amount AS BIGINT)");
  });

  it("tells a field after a name from a value after a word of SQL, as the engine does", () => {
    const v = new QueryValues([p("amount", "long")]);
    for (const field of ["v :amount", "t.v :amount", "v:amount", "CASE WHEN a THEN b END :amount", "1 :amount"])
      expect(v.used(`SELECT ${field} FROM t`), field).toEqual([]);
    for (const read of [
      "SELECT :amount",
      "SELECT a FROM t LIMIT :amount",
      "SELECT a BETWEEN 1 AND :amount",
      "SELECT CASE WHEN a THEN :amount ELSE 1 END",
      "SELECT a FROM t WHERE a like :amount",
      "SELECT 'a' :amount",
      "SELECT a + :amount",
      "SELECT a -- v\n, :amount",
    ])
      expect(v.used(read), read).toHaveLength(1);
  });

  it("takes a parameter after a hint", () => {
    const v = new QueryValues([p("amount", "long", "5")]);
    for (const sql of ["SELECT /*+ BROADCAST(t) */ :amount FROM t", "SELECT /*+ COALESCE(1) */ /* a */ :amount FROM t"])
      expect(v.bound(sql), sql).toEqual({ amount: { value: "5", type: "BIGINT" } });
    expect(v.used("SELECT f(x) /* a */ :amount")).toEqual([]);
  });

  it("asks for what has neither a value nor a default, and for one of another type", () => {
    const v = new QueryValues([p("region", "string", "EU"), p("days", "long"), p("unread", "long")]);
    const sql = "SELECT :region, :days";
    expect(v.missing(sql)).toBe("days");
    expect(v.asked).toBe(true);
    v.typed[":days"] = "seven";
    expect(v.missing(sql)).toBe("days");
    v.typed[":days"] = " 7 ";
    expect(v.missing(sql)).toBeUndefined();
    expect(v.asked).toBe(false);
    v.typed[":region"] = "";
    expect(v.missing(sql)).toBeUndefined();
    expect(v.bound(sql).region).toEqual({ value: "", type: "STRING" });
  });

  it("asks again for a whole number that does not fit in 64 bits", () => {
    const v = new QueryValues([p("l", "long")]);
    const missing = (typed: string) => {
      v.typed[":l"] = typed;
      return v.missing("SELECT :l");
    };
    for (const fits of ["9223372036854775807", "-9223372036854775808", "+5", "0"])
      expect(missing(fits)).toBeUndefined();
    for (const not of ["9223372036854775808", "-9223372036854775809", "1e3", "1.0", "-"])
      expect(missing(not)).toBe("l");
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
    const old = new QueryValues([p("region", "string"), p("days", "long")], { ":region": "US", ":days": "3" });
    const both = new QueryValues([p("region", "string")], { ":region": "EU" }).with(old);
    expect(both.parameters.map((q) => q.name)).toEqual(["days", "region"]);
    expect(both.typed).toEqual({ ":region": "EU", ":days": "3" });
  });

  it("takes its own default over a value given to another text, which counts only where it has none", () => {
    const old = new QueryValues([p("region", "string"), p("days", "long")], { ":region": "US", ":days": "3" });
    const both = new QueryValues([p("region", "string", "EU"), p("days", "long")]).with(old);
    expect(both.parameters.map((q) => both.text(q))).toEqual(["EU", "3"]);
  });

  it.each([
    ["2026-12-31 10:00:00+01:00", "2026-12-31 10:00:00+01:00"],
    ["2026-01-01T10:00Z", "2026-01-01T10:00Z"],
    ["2026-01-01t10:00:00.123456789z", "2026-01-01T10:00:00.123456Z"],
  ])("takes the time %s, as the server does for a default", (text, sent) => {
    const v = new QueryValues([p("at", "timestamp", text)]);
    expect(v.missing("SELECT :at")).toBeUndefined();
    expect(v.bound("SELECT :at").at?.value).toBe(sent);
    expect(v.forJob("SELECT :at").parameters).toEqual([{ name: "at", value: sent }]);
  });

  it.each(["2026-01-01T10:00", "2026-01-01", "2026-01-01T10Z", "2026-01-01T10:00:00.Z"])(
    "does not take %s for a time",
    (text) => expect(new QueryValues([p("at", "timestamp", text)]).missing("SELECT :at")).toBe("at"),
  );

  it("reads a name that every object has", () => {
    const names = ["constructor", "__proto__", "toString"];
    const v = new QueryValues(names.map((name) => p(name, "long", "7")));
    const sql = "SELECT :constructor, :__proto__, :toString";
    expect(v.missing(sql)).toBeUndefined();
    v.typed[":__proto__"] = "8";
    expect(Object.entries(v.bound(sql)).map(([name, b]) => [name, b.value])).toEqual([
      ["constructor", "7"],
      ["__proto__", "8"],
      ["toString", "7"],
    ]);
  });
});
