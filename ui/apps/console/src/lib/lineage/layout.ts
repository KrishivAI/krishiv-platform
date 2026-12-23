// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Places a lineage graph: one column per step from the object in the middle, sources to the left, what is made from it to
// the right. Pure, so the picture is the same for the same answer.
import { DEPTH, type LineageEdge, type LineageGraph, type LineageNode } from "./lineage.ts";

export const CARD = { width: 220, height: 84, across: 72, down: 16 } as const;

export type Card = { node: LineageNode; x: number; y: number; rank: number; more: "up" | "down" | undefined };
export type Line = { key: string; d: string; hidden: boolean; edges: LineageEdge[] };
export type Placed = { cards: Card[]; lines: Line[]; loops: ReadonlySet<string>; width: number; height: number };

export const edgeKey = (e: LineageEdge): string => JSON.stringify([e.from, e.to, e.kind ?? "", e.through_hidden]);

/** One graph out of the first answer and those of the steps opened later. The first answer's own words win. */
export function merge(first: LineageGraph, more: readonly LineageGraph[]): LineageGraph {
  const nodes = new Map<string, LineageNode>();
  const edges = new Map<string, LineageEdge>();
  for (const g of [first, ...more]) {
    for (const n of g.nodes) if (!nodes.has(n.id)) nodes.set(n.id, n);
    for (const e of g.edges) if (!edges.has(edgeKey(e))) edges.set(edgeKey(e), e);
  }
  return {
    ...first,
    nodes: [...nodes.values()],
    edges: [...edges.values()].filter((e) => nodes.has(e.from) && nodes.has(e.to)),
    truncated: first.truncated || more.some((g) => g.truncated),
  };
}

/**
 * The graph without the platform's own copies. A copy that something else hangs from stays: without it the rest would
 * look unrelated.
 */
export function withoutCopies(g: LineageGraph): LineageGraph {
  let nodes = g.nodes;
  let edges = g.edges;
  for (;;) {
    const near = new Map<string, Set<string>>();
    for (const e of edges) {
      if (e.from === e.to) continue;
      near.set(e.from, (near.get(e.from) ?? new Set()).add(e.to));
      near.set(e.to, (near.get(e.to) ?? new Set()).add(e.from));
    }
    const gone = new Set(
      nodes.filter((n) => n.copy && n.id !== g.focus && (near.get(n.id)?.size ?? 0) <= 1).map((n) => n.id),
    );
    if (gone.size === 0) return { ...g, nodes, edges };
    nodes = nodes.filter((n) => !gone.has(n.id));
    edges = edges.filter((e) => !gone.has(e.from) && !gone.has(e.to));
  }
}

/** Steps from the focus along `next`. */
function steps(focus: string, next: ReadonlyMap<string, readonly string[]>): Map<string, number> {
  const at = new Map([[focus, 0]]);
  const queue = [focus];
  for (let i = 0; i < queue.length; i++) {
    const id = queue[i] as string;
    for (const n of next.get(id) ?? []) {
      if (at.has(n)) continue;
      at.set(n, (at.get(id) as number) + 1);
      queue.push(n);
    }
  }
  return at;
}

/** Each node's column: negative before the focus, positive after it. In a circle the nearer side wins. */
export function ranks(g: LineageGraph): Map<string, number> {
  const down = new Map<string, string[]>();
  const up = new Map<string, string[]>();
  for (const e of g.edges) {
    if (e.from === e.to) continue;
    down.set(e.from, [...(down.get(e.from) ?? []), e.to]);
    up.set(e.to, [...(up.get(e.to) ?? []), e.from]);
  }
  const after = steps(g.focus, down);
  const before = steps(g.focus, up);
  const rank = new Map<string, number>();
  for (const n of g.nodes) {
    const a = after.get(n.id);
    const b = before.get(n.id);
    if (a !== undefined && (b === undefined || a <= b)) rank.set(n.id, a);
    else if (b !== undefined) rank.set(n.id, -b);
  }
  // A node on neither side (a source of something made from the focus) goes beside the one it is tied to.
  for (let found = true; found;) {
    found = false;
    for (const e of g.edges) {
      const from = rank.get(e.from);
      const to = rank.get(e.to);
      if (from === undefined && to !== undefined) rank.set(e.from, to - 1);
      else if (to === undefined && from !== undefined) rank.set(e.to, from + 1);
      else continue;
      found = true;
    }
  }
  for (const n of g.nodes) if (!rank.has(n.id)) rank.set(n.id, 0);
  return rank;
}

/** Columns ordered so that a card stands near what it is tied to: the mean place of its neighbours one column nearer. */
function columns(g: LineageGraph, rank: ReadonlyMap<string, number>): Map<number, LineageNode[]> {
  const cols = new Map<number, LineageNode[]>();
  for (const n of [...g.nodes].sort((a, b) => a.name.localeCompare(b.name, "en"))) {
    const r = rank.get(n.id) as number;
    cols.set(r, [...(cols.get(r) ?? []), n]);
  }
  const place = new Map<string, number>();
  for (const r of [...cols.keys()].sort((a, b) => Math.abs(a) - Math.abs(b))) {
    const inner = r > 0 ? r - 1 : r + 1;
    const mean = new Map<string, number>();
    const col = cols.get(r) as LineageNode[];
    for (const n of col) {
      const near = g.edges
        .flatMap((e) => (e.from === n.id ? [e.to] : e.to === n.id ? [e.from] : []))
        .filter((id) => rank.get(id) === inner && place.has(id))
        .map((id) => place.get(id) as number);
      mean.set(n.id, near.length === 0 ? Infinity : near.reduce((a, b) => a + b, 0) / near.length);
    }
    const first = (n: LineageNode) => (n.id === g.focus ? -1 : (mean.get(n.id) as number));
    // Two without a neighbour (Infinity both) keep their order by name.
    col.sort((a, b) => (first(a) === first(b) ? 0 : first(a) - first(b)));
    col.forEach((n, i) => place.set(n.id, i - (col.length - 1) / 2));
  }
  return cols;
}

/** The whole picture. `opened` are the nodes whose next step was already read. */
export function place(g: LineageGraph, opened: ReadonlySet<string> = new Set()): Placed {
  const rank = ranks(g);
  const cols = columns(g, rank);
  const all = [...cols.keys()];
  const least = Math.min(0, ...all);
  const most = Math.max(0, ...all);
  const tallest = Math.max(1, ...[...cols.values()].map((c) => c.length));
  const step = CARD.height + CARD.down;
  const height = tallest * step - CARD.down;
  const at = new Map<string, Card>();
  for (const [r, col] of cols) {
    const top = (height - (col.length * step - CARD.down)) / 2;
    col.forEach((node, i) => {
      at.set(node.id, {
        node,
        rank: r,
        x: (r - least) * (CARD.width + CARD.across),
        y: top + i * step,
        more: moreOf(g, node, r, opened),
      });
    });
  }
  const pairs = new Map<string, Line>();
  const loops = new Set<string>();
  for (const e of g.edges) {
    const a = at.get(e.from);
    const b = at.get(e.to);
    if (!a || !b) continue;
    if (a === b) {
      loops.add(e.from);
      continue;
    }
    const key = JSON.stringify([e.from, e.to, e.through_hidden]);
    const line = pairs.get(key);
    if (line) line.edges.push(e);
    else pairs.set(key, { key, d: curve(a, b), hidden: e.through_hidden, edges: [e] });
  }
  return {
    cards: [...at.values()].sort((a, b) => a.rank - b.rank || a.y - b.y),
    lines: [...pairs.values()],
    loops,
    width: (most - least) * (CARD.width + CARD.across) + CARD.width,
    height,
  };
}

/** Whether there may be more behind a node: it is where an answer stopped, and its next step was not read yet. */
function moreOf(g: LineageGraph, n: LineageNode, r: number, opened: ReadonlySet<string>): Card["more"] {
  if (r === 0 || opened.has(n.id)) return undefined;
  const side = r > 0 ? "down" : "up";
  // Steps through hidden objects count on the server and not here, so the last card behind one may have more too.
  const mine = g.edges.filter((e) => e.from !== e.to && (side === "down" ? e.to : e.from) === n.id);
  const ends = !g.edges.some((e) => e.from !== e.to && (side === "down" ? e.from : e.to) === n.id);
  return Math.abs(r) >= DEPTH || (ends && mine.some((e) => e.through_hidden)) ? side : undefined;
}

/** From the right edge of one card to the left edge of the other; back again when the other stands before it. */
function curve(a: Pick<Card, "x" | "y">, b: Pick<Card, "x" | "y">): string {
  const x1 = a.x + CARD.width;
  const y1 = a.y + CARD.height / 2;
  const y2 = b.y + CARD.height / 2;
  const bend = CARD.across / 2;
  return `M${x1} ${y1}C${x1 + bend} ${y1} ${b.x - bend} ${y2} ${b.x} ${y2}`;
}
