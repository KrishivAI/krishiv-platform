// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The catalog tree's calls, one level at a time: catalogs, a catalog's schemas, a schema's objects, and one object
// for a table's columns. Every list is already filtered to what the caller may USE or READ (X8: hidden means
// absent), so the tree shows each answer as it is. Shared by the SQL editor's side tree and the Catalog explorer
// (UI1-8).
import { api, body } from "#lib/api/client.ts";
import { keys } from "#lib/query.ts";
import type { components } from "#lib/api/schema.gen.ts";

export type CatalogSummary = components["schemas"]["CatalogSummary"];
export type SchemaSummary = components["schemas"]["SchemaSummary"];
export type CatalogObject = components["schemas"]["CatalogObject"];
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
