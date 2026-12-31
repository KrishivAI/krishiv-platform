// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The person's latest queries of this workspace, for the editor's history: a query goes on when its page is closed,
// and nothing of it is kept in browser storage, so the query history is what still knows it.
import { api, body } from "#lib/api/client.ts";
import type { QueryRecord } from "#lib/queries/model.ts";
import { LIVE_POLL_MS } from "#lib/queries/live.ts";
import { keys } from "#lib/query.ts";

/** Older queries are not listed here: the Queries page has them. */
const WINDOW_MS = 7 * 24 * 60 * 60 * 1000;

/** How long the text of a query that ended may still be on its way: the server records the end first, and fills the
 * text in when the engine's own record arrives. */
const TEXT_WAIT_MS = 2 * 60 * 1000;

const at = (r: QueryRecord) => Date.parse(r.submitted_at ?? r.ended_at ?? "") || 0;

/**
 * The queries a person ran from an editor, newest first. A live one says only `other` as its source, so there its
 * console statement tells it from a BI tool's; job runs' and agents' queries are never the person's own typing.
 */
const typed = (r: QueryRecord) =>
  r.source === "sql_editor" || (r.source === "other" && r.phase === "live" && !!r.statement_id);

/** As {@link typed} says, and once each: one that ended while the list was read is in it as live and as ended. */
export function typedQueries(items: readonly QueryRecord[]): QueryRecord[] {
  const rows = new Map<string, QueryRecord>();
  for (const r of items) {
    if (typed(r) && r.statement_text && (r.phase !== "live" || !rows.has(r.id))) rows.set(r.id, r);
  }
  return [...rows.values()].sort((a, b) => at(b) - at(a));
}

/** Whether the list is about to change: a query runs, or one that just ended has no text yet. */
export const changesSoon = (items: readonly QueryRecord[], now: number): boolean =>
  items.some(
    (r) =>
      typed(r) &&
      (r.phase === "live" ||
        (!r.statement_text && !r.statement_hidden && now - Date.parse(r.ended_at ?? "") < TEXT_WAIT_MS)),
  );

export const recentQuery = (ws: string, me: string | undefined) => ({
  queryKey: keys.queryList(ws, "finished", { recent: true, me }),
  queryFn: async () =>
    body(
      await api.GET("/api/v1/w/{ws}/queries", {
        params: {
          path: { ws },
          query: { person: me ?? "", from: new Date(Date.now() - WINDOW_MS).toISOString(), page_size: 50 },
        },
      }),
    ).items,
  select: typedQueries,
  enabled: me !== undefined,
  staleTime: 0,
  retry: false,
  refetchInterval: (q: { state: { data?: QueryRecord[] } }) =>
    q.state.data && changesSoon(q.state.data, Date.now()) ? LIVE_POLL_MS : (false as const),
});
