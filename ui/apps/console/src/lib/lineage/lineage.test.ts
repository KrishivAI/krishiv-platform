// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { coverageOf, pageOf, titleOf } from "./lineage.ts";

describe("pageOf", () => {
  it("leads to an object's page, whatever its name holds", () => {
    expect(pageOf("acme", { full_name: "main.sales.orders" })).toBe("/w/acme/catalog/main/sales/orders");
    expect(pageOf("acme", { full_name: "main.sales.`a.b`" })).toContain("a.b");
  });

  it("leads nowhere for an address or a dropped object", () => {
    expect(pageOf("acme", {})).toBeUndefined();
    expect(pageOf("acme", { full_name: "main.sales.orders", dropped: true })).toBeUndefined();
  });
});

describe("titleOf", () => {
  it("shows an object's own name first and an address whole", () => {
    expect(titleOf({ name: "main.sales.orders", full_name: "main.sales.orders" })).toEqual({
      title: "orders",
      within: "main.sales",
    });
    expect(titleOf({ name: "s3://in/orders" })).toEqual({ title: "s3://in/orders", within: "" });
  });
});

describe("coverageOf", () => {
  it("names the sources that are not recorded, in one order", () => {
    const c = coverageOf([
      { source: "view", since: "2026-12-01T00:00:00Z" },
      { source: "engine", since: "2026-12-02T00:00:00Z" },
      { source: "new_one", since: "2026-12-03T00:00:00Z" },
    ]);
    expect(c.recorded.map((r) => r.source)).toEqual(["engine", "view", "new_one"]);
    expect(c.missing).toEqual(["pipeline", "ingest", "sync"]);
  });
});
