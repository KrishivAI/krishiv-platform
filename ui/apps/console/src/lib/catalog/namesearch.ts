// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Search by part of a name, for the palette and the catalog page's field: one request, one key, one set of rows. The
// server answers only names the person may see, and says nothing of any other.
import { type QueryClient, QueryObserver } from "@tanstack/svelte-query";
import { api, ApiError, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/palette.ts";
import { addressOf } from "./address.ts";
import { catalogKeys } from "./keys.ts";
import { nameParts } from "./objects.ts";

/** The names asked for at once: what a list under a field can show. */
export const NAMES_SHOWN = 20;
/** How long the typing rests before the server is asked. */
export const REST_MS = 180;

/** Something with a page: `path` is a console path without the base. */
export type Item = { id: string; label: string; kind: string; path: string };
/** What the search for `q` has said so far. */
export type Found = { q: string; items: readonly Item[]; more: boolean; state: "asking" | "done" | "failed" };

const KINDS: Readonly<Record<string, () => string>> = {
  catalog: m.paletteKindCatalog,
  schema: m.paletteKindSchema,
  table: m.paletteKindTable,
  view: m.paletteKindView,
  metric_view: m.paletteKindMetricView,
  materialized_view: m.paletteKindMaterializedView,
  streaming_table: m.paletteKindStreamingTable,
  function: m.paletteKindFunction,
  volume: m.paletteKindVolume,
  registered_model: m.paletteKindModel,
  model: m.paletteKindModel,
  index: m.paletteKindIndex,
  mcp_service: m.paletteKindMcpService,
  space: m.paletteKindSpace,
  secret: m.paletteKindSecret,
};
/** An object's kind in words; a kind this console does not know, as the server writes it. */
export const kindWord = (kind: string) => (Object.hasOwn(KINDS, kind) ? KINDS[kind]?.() : undefined) ?? kind;

type Answer = components["schemas"]["SearchAnswer"];
type Catalogs = { pages: { items: { name: string; kind: string }[] }[] };
const NONE: Answer = { items: [], more: false };

/** The visible names that hold `q`, matched part by part when it has dots; the exact name first. */
export const searchQuery = (ws: string, q: string) => ({
  queryKey: catalogKeys.search(ws, q),
  queryFn: async (): Promise<Answer> => {
    try {
      return body(
        await api.GET("/api/v1/w/{ws}/search", { params: { path: { ws }, query: { q, page_size: NAMES_SHOWN } } }),
      );
    } catch (e) {
      // A text that cannot be a name (400), no right to the catalog (403) or a server without the search (404).
      if (e instanceof ApiError && [400, 403, 404].includes(e.status)) return NONE;
      throw e;
    }
  },
  retry: false,
});

/** The found names as rows, with the ids `loadedItems` gives. `foreign`: the names of the external databases known here. */
export function foundItems(ws: string, items: Answer["items"], foreign: readonly string[] = []): Item[] {
  return items.map((i) => {
    const parts = nameParts(i.full_name);
    const external = i.kind === "catalog" && foreign.includes(parts[0] ?? "");
    return {
      id: `${i.kind === "catalog" || i.kind === "schema" ? i.kind : "object"}:${i.id}`,
      label: i.full_name,
      kind: external ? m.paletteKindDatabase() : kindWord(i.kind),
      path: external ? addressOf(ws, "__database", ...parts) : addressOf(ws, ...parts),
    };
  });
}

/** Tells `set` what the search for `q` says, now and at each change, until the returned function is called. */
export function watchFound(client: QueryClient, ws: string, q: string, set: (found: Found) => void) {
  const observer = new QueryObserver(client, searchQuery(ws, q));
  // A search answer does not tell an external database from a catalog; the list of catalogs, once read, does.
  const foreign = () =>
    client
      .getQueryData<Catalogs>(catalogKeys.catalogs(ws))
      ?.pages.flatMap((p) => p.items.filter((c) => c.kind === "foreign").map((c) => c.name)) ?? [];
  const tell = () => {
    const { data, isError } = observer.getCurrentResult();
    set({
      q,
      items: foundItems(ws, data?.items ?? [], foreign()),
      more: data?.more ?? false,
      state: data ? "done" : isError ? "failed" : "asking",
    });
  };
  const stop = observer.subscribe(tell);
  tell();
  return stop;
}
