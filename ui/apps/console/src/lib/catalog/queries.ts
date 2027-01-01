// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The catalog tree's calls, one level at a time: catalogs, a catalog's schemas, a schema's objects, and one object
// for a table's columns. Every list is already filtered to what the caller may USE or READ (hidden means
// absent), so the tree shows each answer as it is. Shared by the SQL editor's side tree and the Catalog explorer.
import { api, body } from "#lib/api/client.ts";
import { catalogKeys as keys } from "#lib/catalog/keys.ts";
import type { components } from "#lib/api/schema.gen.ts";

export type CatalogSummary = components["schemas"]["CatalogItem"];
export type SchemaSummary = components["schemas"]["SchemaItem"];
export type CatalogObject = components["schemas"]["ObjectItem"];
export type CatalogColumn = components["schemas"]["CatalogColumn"];

/** One level reads at most this many rows a page; the tree offers "Show more" after it (TA4.3 cursor). */
export const LEVEL_PAGE = 100;

type Page<T> = { items: T[]; next_page_token?: string | null };
const next = <T>(last: Page<T>) => last.next_page_token ?? undefined;

export const catalogsQuery = (ws: string) => ({
  queryKey: keys.catalogs(ws),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: next<CatalogSummary>,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/catalogs", {
        params: { path: { ws }, query: { page_size: String(LEVEL_PAGE), page_token: pageParam } },
      }),
    ),
});

export const schemasQuery = (ws: string, cat: string) => ({
  queryKey: keys.schemas(ws, cat),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: next<SchemaSummary>,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/catalogs/{cat}/schemas", {
        params: { path: { ws, cat }, query: { page_size: String(LEVEL_PAGE), page_token: pageParam } },
      }),
    ),
});

export const objectsQuery = (ws: string, sch: string) => ({
  queryKey: keys.objects(ws, sch),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: next<CatalogObject>,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/schemas/{sch}/objects", {
        params: { path: { ws, sch }, query: { page_size: String(LEVEL_PAGE), page_token: pageParam } },
      }),
    ),
});

export const objectQuery = (ws: string, id: string) => ({
  queryKey: keys.object(ws, id),
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/objects/{id}", { params: { path: { ws, id } } })),
});

/** Kinds whose grants (and so the owner's name) `GET /grants` answers for; it refuses the others. */
const HAS_GRANTS: readonly string[] = [
  "catalog",
  "schema",
  "table",
  "view",
  "metric_view",
  "materialized_view",
  "streaming_table",
  "function",
  "volume",
  "secret",
];

/** The grants of an object, for its owner's name; off until the object is known, and for a kind without grants. */
export const ownerQuery = (ws: string, of: { kind: string; id: string } | undefined) => {
  const object = of && HAS_GRANTS.includes(of.kind) ? `${of.kind}/${of.id}` : undefined;
  return {
    queryKey: keys.grants(ws, object ?? ""),
    queryFn: async () =>
      body(await api.GET("/api/v1/w/{ws}/grants", { params: { path: { ws }, query: { object: object ?? "" } } })),
    enabled: object !== undefined,
  };
};

/** An owner as the page shows it: the name, or the id when the name cannot be read or is not asked for. */
export const ownerText = (
  read: { isLoading: boolean; data?: components["schemas"]["ObjectGrants"] },
  id: string,
): string => (read.isLoading ? "…" : read.data?.owner?.name || id);

export const datasetKey = (ws: string, name: string) => ["w", ws, "dataset", name] as const;

/** How a dataset that a pipeline fills stands. Any other table, or one that is hidden, is a 404. */
export const stateQuery = (ws: string, name: string) => ({
  queryKey: [...datasetKey(ws, name), "state"] as const,
  queryFn: async () =>
    body(await api.GET("/api/v1/w/{ws}/datasets/{full_name}/state", { params: { path: { ws, full_name: name } } })),
});
