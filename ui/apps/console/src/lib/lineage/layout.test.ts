// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { CARD, merge, place, ranks, withoutCopies } from "./layout.ts";
import type { LineageEdge, LineageGraph, LineageNode } from "./lineage.ts";

const node = (id: string, more: Partial<LineageNode> = {}): LineageNode => ({ id, kind: "table", name: id, ...more });
const edge = (from: string, to: string, more: Partial<LineageEdge> = {}): LineageEdge => ({
  from,
  to,
  through_hidden: false,
  kind: "query",
  ...more,
});
const graph = (edges: LineageEdge[], more: Partial<LineageGraph> = {}): LineageGraph => {
  const ids = new Set(["f", ...edges.flatMap((e) => [e.from, e.to])]);
  return { focus: "f", nodes: [...ids].map((id) => node(id)), edges, truncated: false, coverage: [], ...more };
};
const card = (g: LineageGraph, id: string, opened?: ReadonlySet<string>) =>
  place(g, opened).cards.find((c) => c.node.id === id);

describe("ranks", () => {
  it("puts sources before the object and what is made from it after", () => {
    const r = ranks(graph([edge("raw", "f"), edge("f", "a"), edge("a", "b")]));
    expect(Object.fromEntries(r)).toEqual({ raw: -1, f: 0, a: 1, b: 2 });
  });

  it("takes the shortest way, and the nearer side of a circle", () => {
    const r = ranks(graph([edge("f", "a"), edge("a", "b"), edge("f", "b"), edge("b", "c"), edge("c", "f")]));
    expect(r.get("b")).toBe(1);
    expect(r.get("c")).toBe(-1);
  });

  it("places another source of something made from the object, and a node tied to nothing", () => {
    const g = graph([edge("f", "a"), edge("other", "a")]);
    g.nodes.push(node("alone"));
    const r = ranks(g);
    expect(r.get("other")).toBe(0);
    expect(r.get("alone")).toBe(0);
  });

  it("ignores an edge from a node to itself", () => {
    expect(ranks(graph([edge("f", "f")])).get("f")).toBe(0);
  });
});

describe("place", () => {
  it("draws one object alone", () => {
    const p = place(graph([]));
    expect(p).toMatchObject({ width: CARD.width, height: CARD.height, lines: [] });
    expect(p.cards).toHaveLength(1);
  });

  it("never lays one card over another", () => {
    const g = graph(["a", "b", "c", "d"].flatMap((id) => [edge("f", id), edge(`${id}0`, "f"), edge(id, "end")]));
    const seen = new Set(place(g).cards.map((c) => `${c.x}/${c.y}`));
    expect(seen.size).toBe(g.nodes.length);
    for (const c of place(g).cards) {
      expect(c.x).toBeGreaterThanOrEqual(0);
      expect(c.y).toBeGreaterThanOrEqual(0);
      expect(c.y + CARD.height).toBeLessThanOrEqual(place(g).height);
    }
  });

  it("stands a card beside what it is tied to", () => {
    // By name alone `x` would come first, and its line would cross the other.
    const g = graph([edge("f", "a"), edge("f", "b"), edge("a", "y"), edge("b", "x")]);
    expect(card(g, "y")?.y).toBeLessThan(card(g, "x")?.y as number);
  });

  it("draws one line for two ways between the same objects, and a separate one through hidden objects", () => {
    const g = graph([
      edge("f", "a"),
      edge("f", "a", { kind: "pipeline" }),
      edge("f", "a", { kind: undefined, through_hidden: true }),
    ]);
    const { lines } = place(g);
    expect(lines.map((l) => [l.hidden, l.edges.length])).toEqual([
      [false, 2],
      [true, 1],
    ]);
  });

  it("tells a self edge apart from the lines", () => {
    const p = place(graph([edge("f", "f")]));
    expect(p.lines).toEqual([]);
    expect([...p.loops]).toEqual(["f"]);
  });

  it("offers more where the answer stopped, until that step was read", () => {
    const g = graph([edge("f", "a"), edge("a", "b"), edge("b", "c"), edge("s", "f")]);
    expect(card(g, "c")?.more).toBe("down");
    expect(card(g, "c", new Set(["c"]))?.more).toBeUndefined();
    expect(card(g, "b")?.more).toBeUndefined();
    expect(card(g, "s")?.more).toBeUndefined();
  });

  it("offers more behind hidden objects, whose steps are not counted here", () => {
    const g = graph([edge("f", "a", { through_hidden: true }), edge("s", "f", { through_hidden: true })]);
    expect(card(g, "a")?.more).toBe("down");
    expect(card(g, "s")?.more).toBe("up");
  });
});

describe("merge", () => {
  it("adds a later step once, and keeps that something was left out", () => {
    const first = graph([edge("f", "a")]);
    const next = graph([edge("f", "a"), edge("a", "b")], { truncated: true });
    const g = merge(first, [next, next]);
    expect(g.nodes.map((n) => n.id)).toEqual(["f", "a", "b"]);
    expect(g.edges).toHaveLength(2);
    expect(g.truncated).toBe(true);
    expect(g.focus).toBe("f");
  });

  it("drops an edge to a node no answer names", () => {
    const g = graph([edge("f", "a")]);
    g.nodes = g.nodes.filter((n) => n.id !== "a");
    expect(merge(g, []).edges).toEqual([]);
  });
});

describe("withoutCopies", () => {
  const copies = (g: LineageGraph, ...ids: string[]) => ({
    ...g,
    nodes: g.nodes.map((n) => (ids.includes(n.id) ? { ...n, copy: true } : n)),
  });

  it("leaves out copies, and copies of copies", () => {
    const g = withoutCopies(copies(graph([edge("f", "a"), edge("f", "c"), edge("c", "cc")]), "c", "cc"));
    expect(g.nodes.map((n) => n.id)).toEqual(["f", "a"]);
    expect(g.edges).toHaveLength(1);
  });

  it("keeps a copy that something else is made from, and the object itself", () => {
    const g = withoutCopies(copies(graph([edge("f", "c"), edge("c", "a")]), "c", "f"));
    expect(g.nodes.map((n) => n.id)).toEqual(["f", "c", "a"]);
  });
});
