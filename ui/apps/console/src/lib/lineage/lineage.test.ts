// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { coverageOf, graphOf, nameOf, neighboursOf, nodeKey, pageOf, titleOf } from "./lineage.ts";
import { nearText, shortName, unreadText } from "./words.ts";

describe("unreadText", () => {
  const view = (name: string) => ({ kind: "view", id: name, name });
  const said = (names: string[], total: number, table = true) =>
    unreadText(
      { not_recorded: [], incomplete: names.map(view), incomplete_total: total },
      "main.sales.order",
      table,
      "en",
    );
  it("names each view that could not be read, and counts the rest", () => {
    expect(said([], 0)).toBe("");
    expect(said(["main.f.a"], 1)).toBe("f.a could not be read and may use this table too.");
    expect(said(["main.f.a", "other.f.b"], 2, false)).toBe(
      "f.a and other.f.b could not be read and may use this view too.",
    );
    expect(said(["main.f.a"], 3)).toBe("f.a and 2 more could not be read and may use this table too.");
  });
});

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

describe("neighboursOf", () => {
  const node = (id: string) => ({ id, kind: "table", name: `main.sales.${id}`, dropped: false });
  const edge = (source: string, target: string) => ({ source, target });
  const g = graphOf("f", {
    nodes: ["f", "a", "b", "c", "far"].map(node),
    edges: [edge("a", "f"), edge("f", "f"), edge("f", "c"), edge("c", "far"), edge("gone", "f")],
    through_hidden: [edge("b", "f"), edge("a", "f"), edge("f", "c")],
    truncated: false,
    coverage: [],
  });
  const read = (way: "up" | "down") => neighboursOf(g, way).map((n) => [n.node.id, n.through_hidden]);

  it("takes one step each way, without the object itself or one that was not described", () => {
    expect(read("up")).toEqual([
      ["a", false],
      ["b", true],
    ]);
    expect(read("down")).toEqual([["c", false]]);
  });
});

describe("shortName", () => {
  it("leaves out the catalog only when it is the same one", () => {
    const of = "main.sales.orders";
    expect(shortName({ id: "table:a", name: "main.raw.events" }, of)).toBe("raw.events");
    expect(shortName({ id: "table:a", name: "other.raw.events" }, of)).toBe("other.raw.events");
    expect(shortName({ id: "table:a", name: null }, of)).toBe("table:a");
  });
});

describe("nearText", () => {
  const node = { id: "table:a", kind: "table", name: "main.raw.events", dropped: false };
  it("says what it is, and what is worth knowing of the way to it", () => {
    expect(nearText({ node, through_hidden: false })).toBe("Table");
    expect(nearText({ node: { ...node, dropped: true }, through_hidden: true })).toMatch(/^Table, .+, .+/);
  });
});
