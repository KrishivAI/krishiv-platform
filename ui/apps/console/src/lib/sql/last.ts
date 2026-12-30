// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The person's latest queries of this workspace, for the editor's history: a query goes on when its page is closed,
// and nothing of it is kept in browser storage, so the query history is what still knows it.
import { api, body } from "#lib/api/client.ts";
import { type QueryRecord } from "#lib/queries/model.ts";
import { LIVE_POLL_MS } from "#lib/queries/live.ts";
import { keys } from "#lib/query.ts";

/** Older queries are not listed here: the Queries page has them. */
const WINDOW_MS = 7 * 24 * 60 * 60 * 1000;

const at = (r: QueryRecord) => Date.parse(r.submitted_at ?? r.ended_at ?? "") || 0;

/**
 * The queries a person ran from an editor, newest first. A live one says only `other` as its source, so there its
 * console statement tells it from a BI tool's; job runs' and agents' queries are never the person's own typing.
 */
export function typedQueries(items: readonly QueryRecord[]): QueryRecord[] {
  return items
    .filter((r) => r.source === "sql_editor" || (r.source === "other" && r.phase === "live" && !!r.statement_id))
    .filter((r) => !!r.statement_text)
    .sort((a, b) => at(b) - at(a));
}

export const recentQuery = (ws: string, me: string | undefined) => ({
  queryKey: keys.queryList(ws, "finished", { recent: true, me }),
  queryFn: async () =>
    typedQueries(
      body(
        await api.GET("/api/v1/w/{ws}/queries", {
          params: {
            path: { ws },
            query: { person: me ?? "", from: new Date(Date.now() - WINDOW_MS).toISOString(), page_size: 50 },
          },
        }),
      ).items,
    ),
  enabled: me !== undefined,
  staleTime: 0,
  retry: false,
  refetchInterval: (q: { state: { data?: QueryRecord[] } }) =>
    q.state.data?.some((r) => r.phase === "live") ? LIVE_POLL_MS : (false as const),
});
