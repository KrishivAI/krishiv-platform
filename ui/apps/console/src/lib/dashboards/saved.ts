// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The saved queries that panels and filters name, read by those names.
import type { QueryClient } from "@tanstack/svelte-query";
import { api, ApiError, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import type { Panel } from "./document.ts";

type Schemas = components["schemas"];

/** One saved query by its name, which is what a document holds. The server reads one by its id, so the id is asked
 * for first. */
export const savedQueryQuery = (ws: string, name: string) => ({
  queryKey: ["w", ws, "saved-query", "one", name] as const,
  queryFn: async (): Promise<Schemas["SavedQueryObject"]> => {
    const { items } = body(
      await api.GET("/api/v1/w/{ws}/saved-queries", { params: { path: { ws }, query: { name, page_size: 1 } } }),
    );
    const id = items.find((q) => q.name === name)?.id;
    if (id === undefined) throw new ApiError(404, undefined);
    return body(
      await api.GET("/api/v1/w/{ws}/saved-queries/{saved_query}", { params: { path: { ws, saved_query: id } } }),
    );
  },
  staleTime: 60_000,
});

/** One saved state of a query. A query made again under a deleted one's name starts at version 1 too, so the id is in it. */
export const savedMark = (q: Pick<Schemas["SavedQueryObject"], "id" | "version">): string => `${q.id}/${q.version}`;

/** The text of a saved query. */
export const sqlOf = (q: Schemas["SavedQueryObject"]): string => {
  const { sql } = q.document as { sql?: unknown };
  return typeof sql === "string" ? sql : "";
};

/**
 * The documents of the saved queries the panels name; one the reader may not see is left out. `ran`: when the panels ran
 * last, 0 before. A run takes the queries as they are then, so they are read again with each; until they are there, the
 * ones before count.
 */
export function savedTextsQuery(ws: string, panels: readonly Panel[], client: QueryClient, ran: number) {
  const names = [...new Set(panels.flatMap((p) => (p.source.type === "saved_query" ? [p.source.name] : [])))].sort();
  return {
    queryKey: ["w", ws, "saved-query", "texts", names, ran] as const,
    queryFn: async () => {
      const read = await Promise.allSettled(
        names.map((name) => client.fetchQuery({ ...savedQueryQuery(ws, name), staleTime: 0 })),
      );
      return new Map<string, unknown>(
        read.flatMap((r, i) => (r.status === "fulfilled" ? [[names[i] ?? "", r.value.document] as const] : [])),
      );
    },
    enabled: names.length > 0 && ran > 0,
    staleTime: Infinity,
    placeholderData: (before: Map<string, unknown> | undefined, query?: { queryKey: readonly unknown[] }) =>
      query?.queryKey[1] === ws ? before : undefined,
  };
}
