// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { coverageOf, graphOf, nameOf, nodeKey, pageOf, titleOf } from "./lineage.ts";

describe("nodeKey", () => {
  it("names a volume as one, and everything else as a table", () => {
    expect(nodeKey({ id: "a", kind: "volume" })).toBe("volume:a");
    expect(nodeKey({ id: "a", kind: "table" })).toBe("table:a");
    expect(nodeKey({ id: "a", kind: "view" })).toBe("table:a");
  });
});

describe("graphOf", () => {
  it("puts both kinds of edge in one list, and says which run through hidden objects", () => {
    const g = graphOf("table:f", {
      nodes: [],
      edges: [{ source: "table:f", target: "table:a" }],
      through_hidden: [{ source: "table:b", target: "table:f" }],
      truncated: true,
      coverage: [],
    });
    expect(g).toEqual({
      focus: "table:f",
      nodes: [],
      edges: [
        { from: "table:f", to: "table:a", through_hidden: false },
        { from: "table:b", to: "table:f", through_hidden: true },
      ],
      truncated: true,
      coverage: [],
    });
  });
});

describe("pageOf", () => {
  it("leads to an object's page, whatever its name holds", () => {
    expect(pageOf("acme", { name: "main.sales.orders", dropped: false, branch_id: null })).toBe(
      "/w/acme/catalog/main/sales/orders",
    );
    expect(pageOf("acme", { name: "main.sales.`a.b`", dropped: false, branch_id: null })).toContain("a.b");
    expect(pageOf("acme", { name: "main.sales.orders", dropped: false })).toBe("/w/acme/catalog/main/sales/orders");
  });

  it("leads nowhere for an object without a name, a dropped one or a branch", () => {
    expect(pageOf("acme", { name: null, dropped: false, branch_id: null })).toBeUndefined();
    expect(pageOf("acme", { dropped: false })).toBeUndefined();
    expect(pageOf("acme", { name: "main.sales.orders", dropped: true, branch_id: null })).toBeUndefined();
    expect(pageOf("acme", { name: "main.sales.orders", dropped: false, branch_id: "br_1" })).toBeUndefined();
  });
});

describe("titleOf", () => {
  it("shows an object's own name first, and the key of one whose name was not recorded", () => {
    expect(titleOf({ id: "table:a", name: "main.sales.orders" })).toEqual({
      title: "orders",
      within: "main.sales",
    });
    expect(titleOf({ id: "table:a", name: null })).toEqual({ title: "table:a", within: "" });
    expect(nameOf({ id: "table:a", name: null })).toBe("table:a");
    expect(titleOf({ id: "table:a" })).toEqual({ title: "table:a", within: "" });
    expect(nameOf({ id: "table:a" })).toBe("table:a");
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
    expect(c.missing).toEqual(["pipeline", "ingest"]);
  });
});
