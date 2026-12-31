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

const PAGE_SIZE = 50;
/** Pages without a single text that are read past before the list shows what it has (and "Show more"). */
const SKIPPED_PAGES = 4;

/** A page and the start of the week it was read with: a page token is good for the same question only. */
type Page = { items: QueryRecord[]; next_page_token?: string | null; from: string };
type PageParam = { token: string; from: string } | undefined;

/** How long the text of a query that ended may still be on its way: the server records the end first, and fills the
 * text in when the engine's own record arrives. */
const TEXT_WAIT_MS = 2 * 60 * 1000;

const at = (r: QueryRecord) => Date.parse(r.submitted_at ?? r.ended_at ?? "") || 0;

/** The queries with their text, newest first and once each: one that ended while the list was read is in it as live and as ended. */
export function typedQueries(items: readonly QueryRecord[]): QueryRecord[] {
  const rows = new Map<string, QueryRecord>();
  for (const r of items) {
    if (r.statement_text && (r.phase !== "live" || !rows.has(r.id))) rows.set(r.id, r);
  }
  return [...rows.values()].sort((a, b) => at(b) - at(a));
}

/** Whether the list is about to change: a query runs, or one that just ended has no text yet. */
export const changesSoon = (items: readonly QueryRecord[], now: number): boolean =>
  items.some(
    (r) =>
      r.phase === "live" ||
      (!r.statement_text && !r.statement_hidden && now - Date.parse(r.ended_at ?? "") < TEXT_WAIT_MS),
  );

export const recentQuery = (ws: string, me: string | undefined) => ({
  queryKey: keys.queryList(ws, "finished", { recent: true, me }),
  queryFn: async ({ pageParam }: { pageParam: PageParam }): Promise<Page> => {
    const from = pageParam?.from ?? new Date(Date.now() - WINDOW_MS).toISOString();
    const items: QueryRecord[] = [];
    let token: string | null | undefined = pageParam?.token;
    for (let skipped = 0; ; skipped++) {
      const page: { items: QueryRecord[]; next_page_token?: string | null } = body(
        await api.GET("/api/v1/w/{ws}/queries", {
          params: {
            path: { ws },
            // Only what was typed in an editor: a person's jobs, agents and tools can send far more than one page.
            query: {
              person: me ?? "",
              source: "sql_editor",
              from,
              page_size: PAGE_SIZE,
              ...(token ? { page_token: token } : {}),
            },
          },
        }),
      );
      items.push(...page.items);
      token = page.next_page_token;
      if (!token || skipped === SKIPPED_PAGES || typedQueries(items).length > 0)
        return { items, next_page_token: token, from };
    }
  },
  initialPageParam: undefined as PageParam,
  getNextPageParam: (last: Page): PageParam =>
    last.next_page_token ? { token: last.next_page_token, from: last.from } : undefined,
  select: (d: { pages: Page[] }) => typedQueries(d.pages.flatMap((p) => p.items)),
  enabled: me !== undefined,
  staleTime: 0,
  retry: false,
  refetchInterval: (q: { state: { data?: { pages: Page[] } } }) =>
    q.state.data?.pages.some((p) => changesSoon(p.items, Date.now())) ? LIVE_POLL_MS : (false as const),
});
