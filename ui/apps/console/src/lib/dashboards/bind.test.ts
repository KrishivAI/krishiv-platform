// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { instantsOf, namesIn, needsPeriod, ownPeriod, readsPeriod, refusesPeriod, withValues } from "./bind.ts";
import { readDashboard } from "./document.ts";

const NOW = Date.parse("2026-12-30T12:00:00Z");
const d = readDashboard({
  title: "Sales",
  time_range: "last_7d",
  variables: [
    { name: "region", label: "Region", kind: { type: "list", values: ["EU", "US"] }, default: null },
    { name: "shop", label: "Shop", kind: { type: "text" }, default: null },
  ],
  panels: [],
});
const none = { range: null, variables: {} };
const query = (sql: string, ...parameters: object[]) => ({ sql, parameters });

describe("instantsOf", () => {
  it("counts back from now, and keeps two instants as they are", () => {
    expect(instantsOf("last_24h", NOW)).toEqual({ from: "2026-12-29T12:00:00.000Z", to: "2026-12-30T12:00:00.000Z" });
    expect(instantsOf("2026-12-01T00:00:00+01:00/2026-12-02T00:00:00Z", NOW)).toEqual({
      from: "2026-11-30T23:00:00.000Z",
      to: "2026-12-02T00:00:00.000Z",
    });
    expect(instantsOf("2026-12-01T00:00:00.123456Z/2026-12-01T01:00:00.1234569+01:00", NOW)).toEqual({
      from: "2026-12-01T00:00:00.123456Z",
      to: "2026-12-01T00:00:00.123456Z",
    });
    expect(instantsOf("2026-12-01T00:00:00.1234569Z/2026-12-01T01:00:00.123456+01:00", NOW)).toBeNull();
    expect(instantsOf("2026-12-01T00:00:00.1234Z/2026-12-01T02:00:00.123456789+01:00", NOW)).toEqual({
      from: "2026-12-01T00:00:00.123400Z",
      to: "2026-12-01T01:00:00.123456Z",
    });
    expect(instantsOf("soon", NOW)).toBeNull();
    expect(instantsOf(null, NOW)).toBeNull();
  });
});

describe("readsPeriod and needsPeriod", () => {
  it("knows a query that reads either end, not one whose filter has that name or that only writes it", () => {
    expect(readsPeriod(query("at >= :time_from"), d)).toBe(true);
    expect(readsPeriod(query("day < :time_to"), d)).toBe(true);
    expect(readsPeriod(query("region = :region -- :time_from"), d)).toBe(false);
    const own = { name: "time_from", label: "From", kind: { type: "text" }, default: null };
    expect(readsPeriod(query("at >= :time_from"), readDashboard({ title: "x", variables: [own], panels: [] }))).toBe(
      false,
    );
    expect(readsPeriod(null, d)).toBe(false);
  });

  it("counts an end that is declared without a value, read or not", () => {
    const from = { name: "time_from", type: "timestamp" };
    expect(needsPeriod(query("SELECT 1", from), d)).toBe(true);
    expect(readsPeriod(query("SELECT 1", from), d)).toBe(false);
    expect(needsPeriod(query("SELECT 1", { ...from, default: "2026-12-01T00:00:00Z" }), d)).toBe(false);
    expect(needsPeriod(query("SELECT 1", { name: "least", type: "long" }), d)).toBe(false);
  });

  it("leaves out an end that is a text with a value of its own: a period would be refused for it", () => {
    const from = { name: "time_from", type: "string", default: "2026" };
    expect(needsPeriod(query("year >= :time_from", from), d)).toBe(false);
    expect(needsPeriod(query("year >= :time_from", { ...from, default: null }), d)).toBe(true);
    expect(needsPeriod(query("year >= :time_from AND at < :time_to", from), d)).toBe(true);
  });
});

describe("namesIn", () => {
  it("finds a value read by name, and nothing in a cast, a text or a comment", () => {
    expect([...namesIn("a >= :time_from AND b = :region AND c = :region")]).toEqual(["time_from", "region"]);
    for (const sql of [
      "SELECT a::int FROM t",
      "SELECT ':x', 'it\\'s :x'",
      "SELECT 1 -- :x",
      "SELECT /* :x */ `:y`",
      "SELECT m[1:2]",
      "SELECT $$:x$$ AS a, $q$ $$ :y $q$",
      "SELECT /* a /* b */ :x */ 1",
      "SELECT /* a /*+ b :x */ 1",
      `SELECT ${"/* ".repeat(9)}${"*/ ".repeat(8)}:x */ 1`,
      "SELECT 1 /* no end /* :x */",
      "SELECT ':x",
    ])
      expect([...namesIn(sql)], sql).toEqual([]);
  });
  it("goes on after a text or a comment where the engine does", () => {
    for (const sql of [
      "SELECT $$:x$$, :a",
      "SELECT $ :a",
      "SELECT /* /* :x */ */ :a",
      "SELECT /* /*+ :x */ :a",
      `SELECT ${"/* ".repeat(9)}:x ${"*/ ".repeat(9)}:a`,
      String.raw`SELECT r'\', :a, ':x'`,
      String.raw`SELECT r'\' || 'b', :a`,
      "SELECT 'it''s :x', :a",
    ])
      expect([...namesIn(sql)], sql).toEqual(["a"]);
  });
  it("knows a field of a value from a value read by name, as the engine does", () => {
    for (const sql of [
      "SELECT v:x, t.v:x.y, v :x, v : x FROM t",
      "SELECT `v`:x, t.`a``b`:x",
      "SELECT v[0]:x, f(v):x, (v) /* :y */ :x",
      "SELECT 1:x, 1. :x, v:x:y",
      "SELECT CASE WHEN a THEN b END:x",
      "SELECT größe:x",
      "SELECT 1 -- a \\\n :x",
    ])
      expect([...namesIn(sql)], sql).toEqual([]);
    for (const sql of [
      "SELECT v:x, :a",
      "SELECT b FROM t WHERE b > :a LIMIT 1",
      "SELECT 7 div :a, b RLIKE :a",
      "SELECT /*+ BROADCAST(t) */ :a",
      "SELECT 'x' :a, \"v\":a",
      "SELECT : a, :`a`",
      "SELECT m[:a], (:a), -:a, b::int + :a",
      "SELECT :a :x",
      "SELECT $$x$$ :a",
    ])
      expect([...namesIn(sql)], sql).toEqual(["a"]);
    expect([...namesIn("SELECT '{}' :a :b")]).toEqual(["a", "b"]);
  });
});

describe("withValues", () => {
  it("gives the period as a timestamp or a day, the chosen one before the dashboard's, and leaves the text", () => {
    const q = query(
      "WHERE at >= :time_from AND day < :time_to",
      { name: "time_from", type: "timestamp" },
      { name: "time_to", type: "date" },
    );
    expect(withValues(q, d, none, NOW)).toEqual({
      text: q.sql,
      parameters: {
        time_from: { value: "2026-12-23T12:00:00.000Z", type: "TIMESTAMP" },
        time_to: { value: "2026-12-30", type: "DATE" },
      },
    });
    expect(withValues(q, d, { range: "last_24h", variables: {} }, NOW)?.parameters.time_from?.value).toBe(
      "2026-12-29T12:00:00.000Z",
    );
  });

  it("reads a variable as the server does: its value, NULL for all, the empty text", () => {
    const q = query(
      "region = :region AND shop = :shop",
      { name: "region", type: "string" },
      { name: "shop", type: "string" },
    );
    expect(withValues(q, d, none, NOW)?.parameters).toEqual({
      region: { value: null, type: "STRING" },
      shop: { value: "", type: "STRING" },
    });
    const chosen = { range: null, variables: { region: "EU", shop: "O'Brien\\" } };
    expect(withValues(q, d, chosen, NOW)?.parameters).toEqual({
      region: { value: "EU", type: "STRING" },
      shop: { value: "O'Brien\\", type: "STRING" },
    });
  });

  it("sends each type as a statement takes it", () => {
    const value = (type: string, text: string) =>
      withValues(query("x = :x", { name: "x", type, default: text }), d, none, NOW)?.parameters.x;
    expect(value("long", "9007199254740993")).toEqual({ value: "9007199254740993", type: "BIGINT" });
    expect(value("double", "+1.5e2")).toEqual({ value: 150, type: "DOUBLE" });
    expect(value("double", "1e999")).toBeUndefined();
    expect(value("boolean", "false")).toEqual({ value: false, type: "BOOLEAN" });
    for (const at of ["2026-12-01 09:30:00Z", "2026-12-01T09:30+01:00", "2026-12-01T09:30:00.5Z"])
      expect(value("timestamp", at)).toEqual({ value: at, type: "TIMESTAMP" });
    // As the server's run reads it: to the microsecond, cut and not rounded.
    for (const [at, cut] of [
      ["2026-12-01T09:30:00.123456Z", "2026-12-01T09:30:00.123456Z"],
      ["2026-12-01T09:30:00.1234567Z", "2026-12-01T09:30:00.123456Z"],
      ["2026-12-01T09:30:00.999999999+01:00", "2026-12-01T09:30:00.999999+01:00"],
    ] as const)
      expect(value("timestamp", at)).toEqual({ value: cut, type: "TIMESTAMP" });
    for (const day of ["2024-02-29", "0001-01-01", "9999-12-30"])
      expect(value("date", day)).toEqual({ value: day, type: "DATE" });
    // Of the right form, and none that the server reads.
    for (const day of ["2026-02-30", "2026-02-29", "2026-13-01", "2026-00-10", "2026-04-00", "9999-12-31"])
      expect(value("date", day), day).toBeUndefined();
    for (const long of [
      "9223372036854775807",
      "-9223372036854775808",
      "+7",
      "00000000000000000001",
      "-00000000000000000000007",
    ])
      expect(value("long", long), long).toEqual({ value: long, type: "BIGINT" });
    for (const long of ["9223372036854775808", "-9223372036854775809", "09223372036854775808"])
      expect(value("long", long), long).toBeUndefined();
    for (const at of [
      "2026-02-30T00:00:00Z",
      "2026-12-01T24:00:00Z",
      "2026-12-01T09:60Z",
      "2026-12-01T09:30:60Z",
      "2026-12-01T09:30:00+24:00",
      "2026-12-01T09:30:00-25:00",
      "2026-12-01T09:30:61Z",
      "2026-12-01T09:30:00+01:60",
      "9999-12-31T00:00:00Z",
    ])
      expect(value("timestamp", at), at).toBeUndefined();
    expect(value("timestamp", "9999-12-31T01:00:00+04:00")?.type).toBe("TIMESTAMP");
    for (const at of ["2026-12-01", "2026-12-01T09:30:00", "2026-12-01T:::Z"])
      expect(value("timestamp", at), at).toBeUndefined();
  });

  it("gives a name that is not declared no value", () => {
    const least = { name: "least", type: "long", default: "5" };
    const open = withValues(query("n > :least AND m > :most", least), d, none, NOW);
    expect(Object.keys(open?.parameters ?? {})).toEqual(["least"]);
  });

  it("is null when a declared parameter has no value of its type, also one the text does not read", () => {
    const least = { name: "least", type: "long" };
    expect(withValues(query("n > :least", { ...least, default: "x" }), d, none, NOW)).toBeNull();
    expect(withValues(query("n > :least", least), d, none, NOW)).toBeNull();
    expect(withValues(query("SELECT 1", least), d, none, NOW)).toBeNull();
  });
});

describe("refusesPeriod", () => {
  const document = (type: string, rest: object = { default: "2026-12-01" }, name = "time_from") => ({
    sql: "at >= :time_from",
    parameters: [{ name, type, ...rest }],
  });
  it("is an end of the period that is no time and has a value of its own", () => {
    expect(refusesPeriod(document("string"), d)).toBe(true);
    expect(refusesPeriod(document("timestamp"), d)).toBe(false);
    expect(refusesPeriod(document("date"), d)).toBe(false);
    expect(refusesPeriod(document("string", {}), d)).toBe(false);
    expect(refusesPeriod(document("string", undefined, "region"), d)).toBe(false);
  });
});

describe("ownPeriod", () => {
  const from = { name: "time_from", type: "timestamp" };
  const document = (p: object) => ({ sql: "at >= :time_from", parameters: [p] });
  it("is a default of the query's own for an end of the period", () => {
    expect(ownPeriod(document({ ...from, default: "2026-12-01T00:00:00Z" }), d)).toBe(true);
    expect(ownPeriod(document(from), d)).toBe(false);
    expect(ownPeriod(document({ name: "least", type: "long", default: "5" }), d)).toBe(false);
  });
  it("is not one that a filter of the same name gives", () => {
    const own = { name: "time_from", label: "From", kind: { type: "text" }, default: null };
    const filtered = readDashboard({ panels: [], variables: [own] });
    expect(ownPeriod(document({ ...from, default: "2026-12-01T00:00:00Z" }), filtered)).toBe(false);
  });
});
