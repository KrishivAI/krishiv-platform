// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Where the cards and lines of a graph go: a column per step, each card one column after the last card that leads to
// it. A line over several columns has a place in each, so that it goes between the cards and not behind them.
import type { IconName } from "../icons.ts";
import type { State } from "./state.ts";

export type GraphNode = {
  id: string;
  title: string;
  under?: string;
  state?: State;
  href?: string;
  /** What it is, for a node without a state. */
  icon?: IconName;
  /** Something in it is wrong; `under` says so in words. */
  tone?: "err";
};
/** `to` comes after `from`; `label` says when, if it is not the usual rule. */
export type GraphEdge = { from: string; to: string; label?: string };

export const CARD = { width: 192, height: 72, across: 48, down: 16 };
/** The height a passing line takes in a column. */
const LANE = 12;
/** The room under the cards for the lines that go back (a cycle). */
const BACK = 28;
const SWEEPS = 6;

export type Card = { node: GraphNode; column: number; x: number; y: number };
export type Line = { from: string; to: string; back: boolean; path: string; head: string };
export type Layout = { width: number; height: number; cards: Card[]; lines: Line[] };

type Place = { id?: string; column: number; order: number; y: number; before: Place[]; after: Place[] };

/** The edges between two different nodes that are both given, each pair once. */
export function drawnEdges(nodes: readonly GraphNode[], edges: readonly GraphEdge[]): GraphEdge[] {
  const ids = new Set(nodes.map((n) => n.id));
  const seen = new Set<string>();
  return edges.filter((e) => {
    const pair = JSON.stringify([e.from, e.to]);
    if (e.from === e.to || !ids.has(e.from) || !ids.has(e.to) || seen.has(pair)) return false;
    seen.add(pair);
    return true;
  });
}

/** Each node's column. In a cycle the node given first goes first; an edge to the same or an earlier column goes back. */
function columnsOf(nodes: readonly GraphNode[], edges: readonly GraphEdge[]): Map<string, number> {
  const next = new Map<string, string[]>(nodes.map((n) => [n.id, []]));
  const waits = new Map<string, number>(nodes.map((n) => [n.id, 0]));
  for (const e of edges) {
    next.get(e.from)?.push(e.to);
    waits.set(e.to, (waits.get(e.to) ?? 0) + 1);
  }
  const column = new Map<string, number>(nodes.map((n) => [n.id, 0]));
  const done = new Set<string>();
  const ready = nodes.filter((n) => waits.get(n.id) === 0).map((n) => n.id);
  let first = 0;
  while (done.size < nodes.length) {
    let id = ready.shift();
    if (id === undefined) {
      while (done.has(nodes[first].id)) first += 1;
      id = nodes[first].id;
    }
    if (done.has(id)) continue;
    done.add(id);
    for (const to of next.get(id) ?? []) {
      if (done.has(to)) continue;
      column.set(to, Math.max(column.get(to) ?? 0, (column.get(id) ?? 0) + 1));
      const left = (waits.get(to) ?? 0) - 1;
      waits.set(to, left);
      if (left === 0) ready.push(to);
    }
  }
  return column;
}

const heightOf = (p: Place) => (p.id === undefined ? LANE : CARD.height);
const xOf = (column: number) => column * (CARD.width + CARD.across);
const middle = (p: Place) => p.y + heightOf(p) / 2;

/** Puts each column in the order of its neighbours' middle, to and fro, so that few lines cross. */
function untangle(columns: Place[][]): void {
  const sort = (column: Place[], side: "before" | "after") => {
    const mean = (p: Place) =>
      p[side].length === 0 ? p.order : p[side].reduce((sum, n) => sum + n.order, 0) / p[side].length;
    const at = new Map(column.map((p) => [p, mean(p)]));
    column.sort((a, b) => (at.get(a) ?? 0) - (at.get(b) ?? 0) || a.order - b.order);
    column.forEach((p, i) => (p.order = i));
  };
  for (let sweep = 0; sweep < SWEEPS; sweep += 1) {
    if (sweep % 2 === 0) for (const column of columns.slice(1)) sort(column, "before");
    else for (const column of columns.slice(0, -1).reverse()) sort(column, "after");
  }
  for (const column of columns.slice(1)) sort(column, "before");
}

const curve = (x1: number, y1: number, x2: number, y2: number) => {
  const bend = (x2 - x1) / 2;
  return `C${x1 + bend} ${y1} ${x2 - bend} ${y2} ${x2} ${y2}`;
};

export function layout(nodes: readonly GraphNode[], edges: readonly GraphEdge[]): Layout {
  if (nodes.length === 0) return { width: 0, height: 0, cards: [], lines: [] };
  const drawn = drawnEdges(nodes, edges);
  const columnOf = columnsOf(nodes, drawn);
  const columns: Place[][] = Array.from({ length: Math.max(...columnOf.values()) + 1 }, () => []);
  const add = (column: number, id?: string): Place => {
    const place: Place = { id, column, order: columns[column].length, y: 0, before: [], after: [] };
    columns[column].push(place);
    return place;
  };
  const places = new Map(nodes.map((n) => [n.id, add(columnOf.get(n.id) ?? 0, n.id)]));

  const routes = drawn.flatMap((edge) => {
    const [from, to] = [places.get(edge.from), places.get(edge.to)];
    if (!from || !to) return [];
    if (to.column <= from.column) return [{ edge, route: [from, to], back: true }];
    const route = [from];
    for (let c = from.column + 1; c < to.column; c += 1) route.push(add(c));
    route.push(to);
    route.slice(1).forEach((place, i) => {
      place.before.push(route[i]);
      route[i].after.push(place);
    });
    return [{ edge, route, back: false }];
  });

  untangle(columns);
  const tall = (column: Place[]) => column.reduce((sum, p) => sum + heightOf(p) + CARD.down, -CARD.down);
  const height = Math.max(...columns.map(tall));
  for (const column of columns) {
    let y = (height - tall(column)) / 2;
    for (const place of column) {
      place.y = y;
      y += heightOf(place) + CARD.down;
    }
  }

  const lines = routes.map(({ edge, route, back }): Line => {
    const [from, to] = [route[0], route[route.length - 1]];
    if (back) {
      const [x1, x2] = [xOf(from.column) + CARD.width * 0.6, xOf(to.column) + CARD.width * 0.4];
      const [y1, y2, low] = [from.y + CARD.height, to.y + CARD.height, height + BACK];
      return {
        from: edge.from,
        to: edge.to,
        back,
        path: `M${x1} ${y1}C${x1} ${low} ${x2} ${low} ${x2} ${y2}`,
        head: `M${x2 - 4} ${y2 + 6}L${x2} ${y2}L${x2 + 4} ${y2 + 6}`,
      };
    }
    let path = "";
    route.slice(1).forEach((place, i) => {
      const last = route[i];
      const x = xOf(last.column) + CARD.width;
      path += i === 0 ? `M${x} ${middle(last)}` : `L${x} ${middle(last)}`;
      path += curve(x, middle(last), xOf(place.column), middle(place));
    });
    const [x, y] = [xOf(to.column), middle(to)];
    return { from: edge.from, to: edge.to, back, path, head: `M${x - 6} ${y - 4}L${x} ${y}L${x - 6} ${y + 4}` };
  });

  const byId = new Map(nodes.map((n) => [n.id, n]));
  const cards = columns.flatMap((column) =>
    column.flatMap((p): Card[] => {
      const node = p.id === undefined ? undefined : byId.get(p.id);
      return node ? [{ node, column: p.column, x: xOf(p.column), y: p.y }] : [];
    }),
  );
  return {
    width: xOf(columns.length - 1) + CARD.width,
    height: height + (lines.some((l) => l.back) ? BACK : 0),
    cards,
    lines,
  };
}
