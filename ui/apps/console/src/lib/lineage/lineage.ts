// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Where an object's data comes from and goes to, what a change of it would affect, and the two changes that ask first:
// rename and drop.
import { api, body, ifMatch } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { catalogKeys as keys } from "#lib/catalog/keys.ts";
import { addressOf } from "#lib/catalog/address.ts";
import { nameParts, type ObjectItem } from "#lib/catalog/objects.ts";

type Answer = components["schemas"]["LineageGraphAnswer"];
export type LineageNode = components["schemas"]["LineageGraphNode"];
export type LineageImpact = components["schemas"]["LineageImpactAnswer"];
export type LineageUsedBy = components["schemas"]["LineageUsedByAnswer"];
export type LineageCoverage = components["schemas"]["LineageCoveredSource"];
/** Data went from one node to another, or only through objects the reader cannot see. */
export type LineageEdge = { from: string; to: string; through_hidden: boolean };
/** One answer as the picture needs it: which node it is about, and both kinds of edge in one list. */
export type LineageGraph = Pick<Answer, "nodes" | "truncated" | "coverage"> & { focus: string; edges: LineageEdge[] };
export type DropAnswer = components["schemas"]["DropAnswer"];
export type Direction = "up" | "down" | "both";

/** The changes whose effects can be asked for. */
export type Change = { change: "drop" | "rename" } | { change: "drop_column"; column: string };

/** How far the first graph reaches on each side. */
export const DEPTH = 3;

/** An object's own node: the main line of a table or anything read like one, or a whole volume. */
export const nodeKey = (o: Pick<ObjectItem, "id" | "kind">): string =>
  `${o.kind === "volume" ? "volume" : "table"}:${o.id}`;

/** Whether an object is called a table in a sentence; the other kinds here are views. */
export const isTable = (kind: string): boolean => kind === "table" || kind === "streaming_table";

export function graphOf(focus: string, a: Answer): LineageGraph {
  const edges = (list: Answer["edges"], through_hidden: boolean) =>
    list.map((e) => ({ from: e.source, to: e.target, through_hidden }));
  return {
    focus,
    nodes: a.nodes,
    edges: [...edges(a.edges, false), ...edges(a.through_hidden, true)],
    truncated: a.truncated,
    coverage: a.coverage,
  };
}

export const graphQuery = (
  ws: string,
  node: string,
  copies: boolean,
  direction: Direction = "both",
  depth: number = DEPTH,
) => ({
  queryKey: keys.lineage(ws, node, direction, depth, copies),
  queryFn: async ({ signal }: { signal: AbortSignal }): Promise<LineageGraph> =>
    graphOf(
      node,
      body(
        await api.GET("/api/v1/w/{ws}/lineage/graph", {
          params: { path: { ws }, query: { node, direction, depth: String(depth), copies: copies ? "true" : "false" } },
          signal,
        }),
      ),
    ),
});

export const impactQuery = (ws: string, node: string, of: Change) => {
  const column = of.change === "drop_column" ? of.column : undefined;
  return {
    queryKey: keys.impact(ws, node, of.change, column),
    queryFn: async ({ signal }: { signal: AbortSignal }): Promise<LineageImpact> =>
      body(
        await api.GET("/api/v1/w/{ws}/lineage/impact", {
          params: { path: { ws }, query: { node, change: of.change, ...(column === undefined ? {} : { column }) } },
          signal,
        }),
      ),
  };
};

/** The definitions that use a node, a page at a time. */
export const usedByQuery = (ws: string, node: string) => ({
  queryKey: keys.usedBy(ws, node),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: LineageUsedBy) => last.next_page_token ?? undefined,
  queryFn: async ({
    pageParam,
    signal,
  }: {
    pageParam: string | undefined;
    signal: AbortSignal;
  }): Promise<LineageUsedBy> =>
    body(
      await api.GET("/api/v1/w/{ws}/lineage/used-by", {
        params: { path: { ws }, query: { node, page_size: 50, page_token: pageParam } },
        signal,
      }),
    ),
});

/** How many days something dropped now can be brought back. */
export const keptDaysQuery = (ws: string) => ({
  queryKey: [...keys.dropped(ws, {}), "days"],
  queryFn: async ({ signal }: { signal: AbortSignal }): Promise<number> =>
    body(await api.GET("/api/v1/w/{ws}/dropped", { params: { path: { ws }, query: { page_size: "1" } }, signal }))
      .retention_days,
});

/** Drops the version the page showed (`If-Match`): a 412 means someone changed the object since. */
export async function dropObject(ws: string, o: Pick<ObjectItem, "id" | "version">): Promise<DropAnswer> {
  return body(
    await api.DELETE("/api/v1/w/{ws}/objects/{id}", {
      params: { path: { ws, id: o.id }, header: ifMatch(o.version) },
    }),
  );
}

/** Gives an object a new last name part. The route takes no version. */
export async function renameObject(ws: string, id: string, name: string): Promise<ObjectItem> {
  return body(await api.POST("/api/v1/w/{ws}/objects/{id}:rename", { params: { path: { ws, id } }, body: { name } }));
}

/** A node's page, or nothing where there is none: a dropped object, or a branch, whose name is that of the main line.
 * The server leaves out a name or a branch that is not there. */
export const pageOf = (
  ws: string,
  n: Pick<LineageNode, "name"> & Partial<Pick<LineageNode, "dropped" | "branch_id">>,
): string | undefined => (!n.name || n.dropped || n.branch_id ? undefined : addressOf(ws, ...nameParts(n.name)));

/** A node right beside another, or beside it but for objects the reader cannot see. */
export type Near = { node: LineageNode; through_hidden: boolean };

/** What the graph's object is made from (`up`) or what is made from it (`down`), one step away, in the order answered. */
export function neighboursOf(g: LineageGraph, way: "up" | "down"): Near[] {
  const found = new Map<string, Near>();
  for (const e of g.edges) {
    const [at, other] = way === "up" ? [e.to, e.from] : [e.from, e.to];
    if (at !== g.focus || other === g.focus) continue;
    const node = g.nodes.find((n) => n.id === other);
    // A direct way says more than one through what is hidden.
    if (node && (!found.has(other) || !e.through_hidden)) found.set(other, { node, through_hidden: e.through_hidden });
  }
  return [...found.values()];
}

/** What a node is called: its full name, or its key when no name was recorded before it was dropped. */
export const nameOf = (n: Pick<LineageNode, "id" | "name">): string => n.name ?? n.id;

/** A node's name in two parts: what to read first, and where it is. */
export function titleOf(n: Pick<LineageNode, "id" | "name">): { title: string; within: string } {
  if (!n.name) return { title: n.id, within: "" };
  const parts = nameParts(n.name);
  return { title: parts.at(-1) ?? n.name, within: parts.slice(0, -1).join(".") };
}

/** The kinds of source lineage knows, in the order the coverage line names them. */
export const SOURCES = ["engine", "pipeline", "ingest", "view", "sync"] as const;

/** Which sources are recorded, and which of the known ones are not. External databases are named only once they are
 * recorded: nothing copies to one before that. A source this page does not know stays listed. */
export function coverageOf(coverage: readonly LineageCoverage[]) {
  const order = (s: string) => {
    const at = (SOURCES as readonly string[]).indexOf(s);
    return at < 0 ? SOURCES.length : at;
  };
  return {
    recorded: [...coverage].sort((a, b) => order(a.source) - order(b.source)),
    missing: SOURCES.filter((s) => s !== "sync" && !coverage.some((c) => c.source === s)),
  };
}
