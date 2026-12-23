// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Where an object's data comes from and goes to, what a change of it would affect, and the two changes that ask first:
// rename and drop.
import { api, body, ifMatch } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { catalogKeys as keys } from "#lib/catalog/keys.ts";
import { addressOf, nameParts, type ObjectItem } from "#lib/catalog/objects.ts";

export type LineageNode = components["schemas"]["LineageNode"];
export type LineageEdge = components["schemas"]["LineageEdge"];
export type LineageGraph = components["schemas"]["LineageGraph"];
export type LineageImpact = components["schemas"]["LineageImpact"];
export type LineageCoverage = components["schemas"]["LineageCoverage"];
export type DropAnswer = components["schemas"]["DropAnswer"];
export type Direction = "up" | "down" | "both";

/** The changes whose effects can be asked for. */
export type Change = { change: "drop" | "rename" } | { change: "drop_column"; column: string };

/** How far the first graph reaches on each side. */
export const DEPTH = 3;

export const graphQuery = (ws: string, node: string, direction: Direction = "both", depth: number = DEPTH) => ({
  queryKey: keys.lineage(ws, node, direction, depth),
  queryFn: async ({ signal }: { signal: AbortSignal }): Promise<LineageGraph> =>
    body(
      await api.GET("/api/v1/w/{ws}/lineage/graph", {
        params: { path: { ws }, query: { node, direction, depth } },
        signal,
      }),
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

/** A node's page, or nothing for one without a page (an outside address, a path, a dropped object). */
export const pageOf = (ws: string, n: Pick<LineageNode, "full_name" | "dropped">): string | undefined =>
  n.full_name === undefined || n.dropped ? undefined : addressOf(ws, ...nameParts(n.full_name));

/** A node's name in two parts: what to read first, and where it is. An address without a full name stays whole. */
export function titleOf(n: Pick<LineageNode, "name" | "full_name">): { title: string; within: string } {
  if (n.full_name === undefined) return { title: n.name, within: "" };
  const parts = nameParts(n.full_name);
  return { title: parts.at(-1) ?? n.name, within: parts.slice(0, -1).join(".") };
}

/** The kinds of source lineage knows, in the order the coverage line names them. */
export const SOURCES = ["engine", "dbt", "pipeline", "ingest", "view", "sync"] as const;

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
