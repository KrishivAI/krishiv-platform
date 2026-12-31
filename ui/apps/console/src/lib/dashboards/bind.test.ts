// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { instantsOf, readsPeriod, withValues } from "./bind.ts";
import { readDashboard } from "./document.ts";
import { readsParameters } from "./edit.ts";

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
    expect(instantsOf("soon", NOW)).toBeNull();
    expect(instantsOf(null, NOW)).toBeNull();
  });
});

describe("readsPeriod", () => {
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
});

describe("withValues", () => {
  it("puts the period in as a timestamp or a day, the chosen one before the dashboard's", () => {
    const q = query(
      "WHERE at >= :time_from AND day < :time_to",
      { name: "time_from", type: "timestamp" },
      { name: "time_to", type: "date" },
    );
    expect(withValues(q, d, none, NOW)).toBe(
      "WHERE at >= CAST('2026-12-23T12:00:00.000Z' AS TIMESTAMP) AND day < CAST('2026-12-30' AS DATE)",
    );
    expect(withValues(q, d, { range: "last_24h", variables: {} }, NOW)).toContain("'2026-12-29T12:00:00.000Z'");
  });

  it("reads a variable as the server does: its value, NULL for all, the empty text", () => {
    const q = query(
      "region = :region AND shop = :shop",
      { name: "region", type: "string" },
      { name: "shop", type: "string" },
    );
    expect(withValues(q, d, none, NOW)).toBe("region = CAST(NULL AS STRING) AND shop = ''");
    expect(withValues(q, d, { range: null, variables: { region: "EU" } }, NOW)).toContain("CAST('EU' AS STRING)");
  });

  it("keeps a value inside its literal", () => {
    const q = query("shop = :shop", { name: "shop", type: "string" });
    expect(withValues(q, d, { range: null, variables: { shop: "a' OR 1=1 --\\" } }, NOW)).toBe(
      "shop = CAST('a\\' OR 1=1 --\\\\' AS STRING)",
    );
  });

  it("leaves text, comments and `::` alone, and a name that is not declared", () => {
    const at = { name: "time_from", type: "timestamp" };
    const same = "SELECT ':time_from', a::time_from -- :time_from";
    expect(withValues(query(same, at), d, none, NOW)).toBe(same);
    const least = { name: "least", type: "long", default: "5" };
    const open = withValues(query("n > :least AND m > :most", least), d, none, NOW);
    expect(open).toBe("n > CAST('5' AS BIGINT) AND m > :most");
    expect(readsParameters(open ?? "")).toBe(true);
  });

  it("is null when a declared parameter has no value of its type, also one the text does not read", () => {
    const least = { name: "least", type: "long" };
    expect(withValues(query("n > :least", { ...least, default: "x" }), d, none, NOW)).toBeNull();
    expect(withValues(query("n > :least", least), d, none, NOW)).toBeNull();
    expect(withValues(query("SELECT 1", least), d, none, NOW)).toBeNull();
  });
});
