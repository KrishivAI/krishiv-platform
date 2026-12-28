// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The query of a list of result shares, apart from results.ts: the shared lists load it with the page, and the words
// and the table only when there is a result to show.
import { api, body } from "#lib/api/client.ts";
import { shareKeys } from "./keys.ts";

export const resultList = (ws: string, direction: "with_me" | "by_me", enabled = true) => ({
  queryKey: shareKeys.resultList(ws, direction),
  queryFn: async ({ pageParam }: { pageParam: string }) =>
    body(
      await api.GET("/api/v1/w/{ws}/result-shares", {
        params: { path: { ws }, query: { direction, ...(pageParam ? { page_token: pageParam } : {}) } },
      }),
    ),
  initialPageParam: "",
  getNextPageParam: (last: { next_page_token?: string }) => last.next_page_token,
  enabled,
});
