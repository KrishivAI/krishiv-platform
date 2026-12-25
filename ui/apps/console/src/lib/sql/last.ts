// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The person's last query of this workspace, for an editor that has run nothing yet: a query goes on when its page is
// closed, and nothing of it is kept in browser storage, so the query history is what still knows it.
import { api, body } from "#lib/api/client.ts";
import { type QueryRecord } from "#lib/queries/model.ts";
import { LIVE_POLL_MS } from "#lib/queries/time.ts";
import { keys } from "#lib/query.ts";

/** Older queries are not offered here: the Queries page has them. */
const WINDOW_MS = 24 * 60 * 60 * 1000;

/**
 * The newest query a person ran from an editor. A live one says only `other` as its source, so there its console
 * statement tells it from a BI tool's; job runs' and agents' queries are never the person's own typing.
 */
export function lastOf(items: readonly QueryRecord[]): QueryRecord | null {
  const typed = items.filter(
    (r) => r.source === "sql_editor" || (r.source === "other" && r.phase === "live" && !!r.statement_id),
  );
  const at = (r: QueryRecord) => Date.parse(r.submitted_at ?? r.ended_at ?? "") || 0;
  return typed.reduce<QueryRecord | null>((best, r) => (best === null || at(r) > at(best) ? r : best), null);
}

export const lastQuery = (ws: string, me: string | undefined, enabled: boolean) => ({
  queryKey: keys.queryList(ws, "finished", { last: true, me }),
  queryFn: async () =>
    lastOf(
      body(
        await api.GET("/api/v1/w/{ws}/queries", {
          params: {
            path: { ws },
            query: { person: me ?? "", from: new Date(Date.now() - WINDOW_MS).toISOString(), page_size: 50 },
          },
        }),
      ).items,
    ),
  enabled: enabled && me !== undefined,
  staleTime: 0,
  // An offer, not the page's content: a failed read leaves the panel as it is.
  retry: false,
  refetchInterval: (q: { state: { data?: QueryRecord | null } }) =>
    q.state.data?.phase === "live" ? LIVE_POLL_MS : (false as const),
});
