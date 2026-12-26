// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { bodyOf, dialectsOf, isDefined, securityOf, signatureOf, withoutShown } from "./definition.ts";

describe("a view's definition", () => {
  it("has Spark's SQL first and leaves out a dialect without text", () => {
    expect(dialectsOf({ dialects: { duckdb: "SELECT 2", ansi: "SELECT 3", spark: "SELECT 1", trino: null } })).toEqual([
      { name: "spark", sql: "SELECT 1" },
      { name: "ansi", sql: "SELECT 3" },
      { name: "duckdb", sql: "SELECT 2" },
    ]);
  });
  it("is unknown to a person the server sent none", () => {
    expect(dialectsOf({ security: "definer" })).toBeUndefined();
    expect(dialectsOf(undefined)).toBeUndefined();
    expect(dialectsOf({ dialects: ["SELECT 1"] })).toBeUndefined();
  });
});

describe("a function's signature", () => {
  it("reads the return type and a list of names with types", () => {
    expect(signatureOf({ signature: { returns: "int" } })).toEqual({ inputs: [], returns: "int" });
    expect(signatureOf({ signature: { params: [{ name: "x", type: "int" }], returns: "int" } })).toEqual({
      inputs: [{ name: "x", type: "int" }],
      returns: "int",
    });
    expect(signatureOf({ signature: [] })).toEqual({ inputs: [] });
  });
  it("keeps what it does not know as JSON, whole", () => {
    const params = [{ name: "x", type: "int", default: "1" }];
    const known = signatureOf({ signature: { params, returns: "int" } });
    expect(known?.returns).toBe("int");
    expect(known?.inputs).toEqual([]);
    expect(JSON.parse(known?.other ?? "")).toEqual({ params });
    expect(JSON.parse(signatureOf({ signature: "x int" })?.other ?? "")).toBe("x int");
  });
  it("is unknown to a person the server sent none", () => {
    expect(signatureOf({ language: "sql" })).toBeUndefined();
    expect(bodyOf({ language: "sql" })).toBeUndefined();
  });
});

describe("the Details tab", () => {
  it("leaves out what the Definition tab shows, for its own kind only", () => {
    const details = { security: "invoker", body: "x", more: 1 };
    expect(withoutShown("function", details)).toEqual({ more: 1 });
    expect(withoutShown("view", details)).toEqual({ body: "x", more: 1 });
    expect(withoutShown("table", details)).toEqual(details);
    expect([isDefined("view"), isDefined("materialized_view"), isDefined("constructor")]).toEqual([true, false, false]);
  });
  it("knows two kinds of access and no other", () => {
    expect(securityOf({ security: "invoker" })).toBe("invoker");
    expect(securityOf({ security: "other" })).toBeUndefined();
  });
});
