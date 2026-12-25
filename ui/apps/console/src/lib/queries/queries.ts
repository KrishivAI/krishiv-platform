// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Queries page's calls (served `GET …/queries`): the live block (queued and running, read again every 5 s while
// the page is visible, until `query.state` exists), the ended list a page at a time, cancel and run again. A list
// answer without `status` holds both phases (live first), so the live block asks for each live state on its own and
// the ended list skips a page that holds only live rows. Cancel goes through the statement that runs the query
// (`QueryRecord.statement_id`), so only the caller's own console statements: someone else's query has no cancel
// route yet.
import { api, body } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/queries.ts";
import { keys } from "#lib/query.ts";
import { addToDraft } from "#lib/sql/drafts.ts";
import { writeFile } from "#lib/sql/files.ts";
import { createFree, FilesNotServed, untitledName } from "#lib/sql/saved.ts";
import { DRAFT } from "#lib/sql/tabs.ts";
import {
  finishedParams,
  inPhase,
  liveParams,
  LIVE_STATES,
  type FilterIds,
  type Filters,
  type QueryRecord,
  type QuerySummary,
} from "./model.ts";
import { LIVE_POLL_MS } from "./time.ts";

/** An ended page and the window's start it was read with, so "Show more" asks for the same window. */
export type FinishedPage = { items: QueryRecord[]; next_page_token?: string | null; from: string };

const PAGE_SIZE = 50;
/** The live block reads one page per live state: queued and running queries are few (the server's page holds up to 1000). */
const LIVE_PAGE_SIZE = 200;
/** Pages of live rows alone the ended list reads past before it shows what it has (and "Show more"). */
const SKIPPED_PAGES = 4;

export const liveQuery = (ws: string, f: Filters, ids: FilterIds, enabled: boolean) => ({
  queryKey: keys.queryList(ws, "live", { f, ids }),
  queryFn: async () => {
    // One read per live state: without a status the server answers ended rows of all time after the live ones.
    const params = liveParams(f, ids);
    const pages = await Promise.all(
      (params.status ? [params.status] : [...LIVE_STATES].reverse()).map(async (status) =>
        body(
          await api.GET("/api/v1/w/{ws}/queries", {
            params: { path: { ws }, query: { ...params, status, page_size: LIVE_PAGE_SIZE } },
          }),
        ),
      ),
    );
    // Running first, then queued.
    return inPhase(
      pages.flatMap((p) => p.items),
      "live",
    );
  },
  enabled,
  staleTime: 0,
  // TanStack stops the interval while the tab is hidden (refetchIntervalInBackground is false).
  refetchInterval: LIVE_POLL_MS,
});

export const finishedQuery = (ws: string, f: Filters, ids: FilterIds, enabled: boolean) => ({
  queryKey: keys.queryList(ws, "finished", { f, ids }),
  queryFn: async ({ pageParam }: { pageParam: { token: string; from: string } | undefined }): Promise<FinishedPage> => {
    // The window starts when the first page is read; later pages keep that start, so no row moves between pages.
    const params = finishedParams(f, ids, Date.now());
    const from = pageParam?.from ?? params.from ?? "";
    const read = async (token: string | undefined) =>
      body(
        await api.GET("/api/v1/w/{ws}/queries", {
          params: {
            path: { ws },
            query: { ...params, from, page_size: PAGE_SIZE, ...(token ? { page_token: token } : {}) },
          },
        }),
      );
    // Without a status the live rows submitted in the window come first and take the page: a page of them alone is
    // passed over (up to `SKIPPED_PAGES` more reads), and past that "Show more" goes on from where this stopped.
    let page = await read(pageParam?.token);
    for (
      let skipped = 0;
      skipped < SKIPPED_PAGES && page.next_page_token && !inPhase(page.items, "history").length;
      skipped++
    )
      page = await read(page.next_page_token);
    return { items: inPhase(page.items, "history"), next_page_token: page.next_page_token, from };
  },
  initialPageParam: undefined as { token: string; from: string } | undefined,
  getNextPageParam: (last: FinishedPage) =>
    last.next_page_token ? { token: last.next_page_token, from: last.from } : undefined,
  enabled,
});

/**
 * Cancels a live query by the statement that runs it. Answers whether it stopped: false when the statement had
 * already ended (the route answers an ended statement as it is).
 */
export async function cancelQuery(ws: string, statement: string): Promise<boolean> {
  const s = body(
    await api.POST("/api/v1/w/{ws}/statements/{statement}:cancel", { params: { path: { ws, statement } } }),
  );
  return s.state !== "succeeded" && s.state !== "failed";
}

/**
 * A query's text opened again in the SQL editor, never run from here: the record holds the text the system tables
 * keep, with its values masked, so the person reads it (a first line says so) and runs it there. It becomes a new
 * file of My files ("Untitled n.sql"), so an unsaved new query in the editor is left as it is. Answers the path.
 * A server without files gets it under the new query's own text instead.
 */
export async function openAgain(ws: string, q: Pick<QuerySummary, "id">): Promise<string> {
  const record = body(await api.GET("/api/v1/w/{ws}/queries/{query_id}", { params: { path: { ws, query_id: q.id } } }));
  if (!record.statement_text) throw new Error(m.runAgainNoText());
  const text = `-- ${m.againMasked()}\n${record.statement_text}\n`;
  try {
    const written = await createFree({ write: (path, t, token) => writeFile(ws, path, t, token) }, untitledName, text);
    return written.path;
  } catch (e) {
    if (!(e instanceof FilesNotServed)) throw e;
    addToDraft(ws, text);
    return DRAFT;
  }
}
