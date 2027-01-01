// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The workspace's connections, a page at a time. Apart from `external.ts`: the Catalog's first page needs only this.
import { api, body } from "#lib/api/client.ts";
import { catalogKeys as keys } from "./keys.ts";

export const connectionsQuery = (ws: string) => ({
  queryKey: keys.connections(ws),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token ?? undefined,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/connections", {
        params: { path: { ws }, query: { page_size: "100", page_token: pageParam } },
      }),
    ),
});
