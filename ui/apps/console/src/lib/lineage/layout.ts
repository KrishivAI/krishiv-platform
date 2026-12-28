// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Places a lineage graph: one column per step from the object in the middle, sources to the left, what is made from it to
// the right. Pure, so the picture is the same for the same answer.
import { DEPTH, type Direction, type LineageEdge, type LineageGraph, type LineageNode, nameOf } from "./lineage.ts";

export const CARD = { width: 220, height: 84, across: 72, down: 16 } as const;

export type Card = { node: LineageNode; x: number; y: number; rank: number; more: Direction | undefined };
export type Line = { key: string; d: string; edge: LineageEdge };
export type Placed = { cards: Card[]; lines: Line[]; loops: ReadonlySet<string>; width: number; height: number };

export const edgeKey = (e: LineageEdge): string => JSON.stringify([e.from, e.to, e.through_hidden]);

/** One graph out of the first answer and those of the steps opened later. The first answer's own words win. As within one
 * answer, a pair joined directly is not also joined through hidden objects. */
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
    edges: [...edges.values()].filter(
      (e) =>
        nodes.has(e.from) &&
        nodes.has(e.to) &&
        !(e.through_hidden && edges.has(edgeKey({ ...e, through_hidden: false }))),
    ),
    truncated: first.truncated || more.some((g) => g.truncated),
  };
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

/** Steps from the focus to each node, downstream (`after`) and upstream (`before`). In a circle a node has both. */
function reach(g: LineageGraph): { after: Map<string, number>; before: Map<string, number> } {
  const down = new Map<string, string[]>();
  const up = new Map<string, string[]>();
  for (const e of g.edges) {
    if (e.from === e.to) continue;
    down.set(e.from, [...(down.get(e.from) ?? []), e.to]);
    up.set(e.to, [...(up.get(e.to) ?? []), e.from]);
  }
  return { after: steps(g.focus, down), before: steps(g.focus, up) };
}

/** Each node's column: negative before the focus, positive after it. In a circle the nearer side wins. */
export function ranks(g: LineageGraph): Map<string, number> {
  const { after, before } = reach(g);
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
  for (const n of [...g.nodes].sort((a, b) => nameOf(a).localeCompare(nameOf(b), "en"))) {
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
  const from = reach(g);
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
        more: moreOf(g, node, r, from, opened),
      });
    });
  }
  const lines: Line[] = [];
  const loops = new Set<string>();
  for (const e of g.edges) {
    const a = at.get(e.from);
    const b = at.get(e.to);
    if (!a || !b) continue;
    if (a === b) {
      loops.add(e.from);
      continue;
    }
    lines.push({ key: edgeKey(e), d: curve(a, b), edge: e });
  }
  return {
    cards: [...at.values()].sort((a, b) => a.rank - b.rank || a.y - b.y),
    lines,
    loops,
    width: (most - least) * (CARD.width + CARD.across) + CARD.width,
    height,
  };
}

/** Where there may be more behind a node: a side on which an answer stopped there and whose next step was not read yet.
 * Each side is judged by its own steps from the focus, so in a circle the side the node does not stand on counts too. */
function moreOf(
  g: LineageGraph,
  n: LineageNode,
  r: number,
  { after, before }: ReturnType<typeof reach>,
  opened: ReadonlySet<string>,
): Card["more"] {
  if (n.id === g.focus || opened.has(n.id)) return undefined;
  const stops = (side: "up" | "down"): boolean => {
    let far = (side === "down" ? after : before).get(n.id);
    // A node no walk from the focus reaches is judged on the side it stands on.
    if (far === undefined && !after.has(n.id) && !before.has(n.id) && (side === "down" ? r > 0 : r < 0)) {
      far = Math.abs(r);
    }
    if (far === undefined) return false;
    // Steps through hidden objects count on the server and not here, so the last card behind one may have more too.
    const mine = g.edges.filter((e) => e.from !== e.to && (side === "down" ? e.to : e.from) === n.id);
    const ends = !g.edges.some((e) => e.from !== e.to && (side === "down" ? e.from : e.to) === n.id);
    return far >= DEPTH || (ends && mine.some((e) => e.through_hidden));
  };
  const down = stops("down");
  const up = stops("up");
  if (down && up) return "both";
  return down ? "down" : up ? "up" : undefined;
}

/** From the right edge of one card to the left edge of the other; back again when the other stands before it. */
function curve(a: Pick<Card, "x" | "y">, b: Pick<Card, "x" | "y">): string {
  const x1 = a.x + CARD.width;
  const y1 = a.y + CARD.height / 2;
  const y2 = b.y + CARD.height / 2;
  const bend = CARD.across / 2;
  return `M${x1} ${y1}C${x1 + bend} ${y1} ${b.x - bend} ${y2} ${b.x} ${y2}`;
}
