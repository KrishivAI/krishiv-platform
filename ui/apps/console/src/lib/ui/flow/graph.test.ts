// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, it } from "vitest";
import { CARD, layout, type GraphEdge, type GraphNode } from "./graph.ts";

const nodes = (ids: string): GraphNode[] => [...ids].map((id) => ({ id, title: id }));
const edges = (pairs: string): GraphEdge[] =>
  pairs
    .split(" ")
    .filter(Boolean)
    .map((p) => ({ from: p[0], to: p[1] }));
const columns = (ids: string, pairs: string) =>
  Object.fromEntries(layout(nodes(ids), edges(pairs)).cards.map((c) => [c.node.id, c.column]));

it("puts a card one column after the last card that leads to it", () => {
  expect(columns("dcba", "ab bc cd ad")).toEqual({ a: 0, b: 1, c: 2, d: 3 });
  expect(columns("abc", "")).toEqual({ a: 0, b: 0, c: 0 });
});

it("draws nothing for no nodes", () => {
  expect(layout([], edges("ab"))).toEqual({ width: 0, height: 0, cards: [], lines: [] });
});

it("leaves out edges to a node that is not there, to itself and given twice", () => {
  const { lines } = layout(nodes("ab"), edges("ab ab aa ax xb"));
  expect(lines.map((l) => l.from + l.to)).toEqual(["ab"]);
});

it("shows every card of a cycle, with one line going back", () => {
  const { cards, lines, height } = layout(nodes("abcd"), edges("ab bc ca cd"));
  expect(cards.map((c) => [c.node.id, c.column])).toEqual([
    ["a", 0],
    ["b", 1],
    ["c", 2],
    ["d", 3],
  ]);
  expect(lines.filter((l) => l.back).map((l) => l.from + l.to)).toEqual(["ca"]);
  expect(height).toBeGreaterThan(CARD.height);
});

it("never puts a card over another, inside the size it gives", () => {
  const { cards, width, height } = layout(nodes("abcdefgh"), edges("ab ac ad ae bf cf df eg ah fh"));
  for (const a of cards) {
    expect(a.x >= 0 && a.y >= 0 && a.x + CARD.width <= width && a.y + CARD.height <= height).toBe(true);
    for (const b of cards)
      if (a !== b && a.column === b.column) expect(Math.abs(a.y - b.y)).toBeGreaterThanOrEqual(CARD.height + CARD.down);
  }
});

it("takes a line over several columns past the cards between, not behind them", () => {
  const { cards, lines } = layout(nodes("abc"), edges("ab bc ac"));
  const b = cards.find((c) => c.node.id === "b");
  const long = lines.find((l) => l.from === "a" && l.to === "c");
  // The straight piece of the long line, across b's column.
  const y = Number(/L[\d.]+ ([\d.]+)/.exec(long?.path ?? "")?.[1]);
  expect(b).toBeDefined();
  expect(y < (b?.y ?? 0) || y > (b?.y ?? 0) + CARD.height).toBe(true);
});

it("orders a column by the cards before it, so that lines do not cross", () => {
  const { cards } = layout(nodes("abyx"), edges("ax by"));
  const y = (id: string) => cards.find((c) => c.node.id === id)?.y ?? NaN;
  expect(y("a")).toBe(y("x"));
  expect(y("b")).toBe(y("y"));
});
