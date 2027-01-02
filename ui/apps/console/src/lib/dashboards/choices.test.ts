// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { choiceSearch, instantOf, localOf, offeredRanges, readChoices, readRange, runBody } from "./choices.ts";
import { readDashboard } from "./document.ts";

const d = readDashboard({
  title: "Sales",
  time_range: "last_7d",
  variables: [
    { name: "region", label: "Region", kind: { type: "list", values: ["EU", "US"] }, default: null },
    { name: "note", label: "Note", kind: { type: "text" }, default: "x" },
    { name: "shop", label: "Shop", kind: { type: "query", query: "shops" }, default: null },
  ],
});

describe("ranges", () => {
  it("reads a last range and two instants, and nothing else", () => {
    expect(readRange("last_24h")).toEqual({ last: 24, unit: "h" });
    expect(readRange("2026-11-01T00:00:00Z/2026-11-02T00:00:00Z")).toEqual({
      from: "2026-11-01T00:00:00Z",
      to: "2026-11-02T00:00:00Z",
    });
    for (const bad of [
      null,
      "",
      "last_0h",
      "last_5y",
      "2026-11-02T00:00:00Z/2026-11-01T00:00:00Z",
      "2026-11-01/2026-11-02",
    ])
      expect(readRange(bad)).toBeNull();
  });

  it("takes a last range as the server does: zeros in front, and at most 3660 days", () => {
    expect(readRange("last_07d")).toEqual({ last: 7, unit: "d" });
    expect(readRange("last_3660d")).not.toBeNull();
    for (const bad of ["last_00h", "last_3661d", "last_523w", "last_00000007d"]) expect(readRange(bad)).toBeNull();
  });

  it("tells two instants of one millisecond apart to the nanosecond, as the server does", () => {
    const range = (from: string, to: string) => readRange(`2026-11-01T00:00:00.${from}Z/2026-11-01T00:00:00.${to}Z`);
    expect(range("000100", "000900")).not.toBeNull();
    expect(range("0001", "0009")).not.toBeNull();
    expect(range("000900", "000100")).toBeNull();
    expect(range("000100", "000100")).toBeNull();
    expect(range("0001001", "0001009")).not.toBeNull();
    expect(range("000000001", "000000002")).not.toBeNull();
    expect(range("0001009", "0001001")).toBeNull();
    expect(range("000100", "000100000")).toBeNull();
  });

  it("offers the document's own range when it is not a preset", () => {
    expect(offeredRanges("last_7d")).toHaveLength(4);
    expect(offeredRanges("last_14d")).toContain("last_14d");
    expect(offeredRanges("nonsense")).toHaveLength(4);
  });

  it("turns a local time into an instant and back", () => {
    const at = instantOf("2026-11-01T08:30");
    expect(at).not.toBeNull();
    expect(localOf(at ?? "")).toBe("2026-11-01T08:30");
    expect(instantOf("")).toBeNull();
  });
});

describe("choices in the address", () => {
  it("drops what the server would refuse", () => {
    const c = readChoices(new URLSearchParams("range=bad&v.region=Mars&v.other=1&v.shop=a%26b"), d);
    expect(c).toEqual({ range: null, variables: { shop: "a&b" } });
    expect(runBody(c)).toEqual({ variables: { shop: "a&b" } });
  });

  it("goes round, and leaves out what is the document's own", () => {
    const c = { range: "last_24h", variables: { region: "EU", note: "", shop: "" } };
    const search = choiceSearch(c, d);
    expect(readChoices(new URLSearchParams(search), d)).toEqual({
      range: "last_24h",
      variables: { region: "EU", note: "" },
    });
    expect(choiceSearch({ range: "last_7d", variables: { note: "x" } }, d)).toBe("");
  });

  it("reads a variable's own choice only, never one from Object.prototype", () => {
    const named = { ...d, variables: [{ ...d.variables[0], name: "constructor", default: null }] };
    expect(choiceSearch({ range: null, variables: {} }, named as typeof d)).toBe("");
  });

  it("offers no range to a dashboard without one", () => {
    const without = { ...d, time_range: null };
    expect(readChoices(new URLSearchParams("range=last_24h"), without).range).toBeNull();
  });
});
