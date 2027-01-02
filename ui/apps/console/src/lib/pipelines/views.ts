// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The materialized views and streaming tables of a workspace, for their list.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { addressOf } from "#lib/catalog/address.ts";
import * as m from "#lib/i18n/gen/pipelines-views.ts";

export type DatasetSummary = components["schemas"]["DatasetSummary"];

export const KINDS = ["materialized_view", "streaming_table"] as const;
export type Kind = (typeof KINDS)[number];

export const kindOf = (word: string | null): Kind | undefined => KINDS.find((k) => k === word);

/** The kind in words. One that this console does not know is shown as it is. */
export function kindText(kind: string): string {
  if (kind === "materialized_view") return m.view();
  return kind === "streaming_table" ? m.stream() : kind;
}

/** By name, a page at a time. A page can be empty and still name a next one: it held only what the person may not see. */
export const viewsQuery = (ws: string, filter: { q: string; kind?: Kind | undefined }) => ({
  // Under "dataset", which an update or a release reads again.
  queryKey: ["w", ws, "dataset", "list", filter] as const,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/datasets", {
        params: {
          path: { ws },
          query: {
            page_size: 50,
            ...(filter.q ? { q: filter.q } : {}),
            ...(filter.kind ? { kind: filter.kind } : {}),
            ...(pageParam ? { page_token: pageParam } : {}),
          },
        },
      }),
    ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token ?? undefined,
});

/** Its page in the catalog, on the tab with its updates. A name with a dot inside a part cannot be split: no address. */
export function viewHref(ws: string, fullName: string): string | undefined {
  const parts = fullName.split(".");
  return parts.length === 3 ? `${addressOf(ws, ...parts)}?tab=updates` : undefined;
}
