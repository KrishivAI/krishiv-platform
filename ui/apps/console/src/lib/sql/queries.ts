// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The SQL editor's calls (BP4, task HQ1-1): run, the statement's state, its result pages and cancel, all through
// `platformd` until either HQ branch exists. The run asks for no wait (`wait_timeout: 0`), so Cancel has an id
// at once; the state then comes from `statement.state` on the tab's stream, with a read every 2 s while the
// stream is down.
import { api, body } from "#lib/api/client.ts";
import { detailOf, readRecord, type QueryRecord } from "#lib/queries/record.ts";
import { keys } from "#lib/query.ts";
import type { ResultPage, Statement, StatementCompletion, StatementEstimate } from "./model.ts";
import { isTerminal } from "./statement.ts";

/** Read the state this often while the stream is not live; 10 s while it is (a lost event costs at most that). */
export const POLL_DOWN_MS = 2_000;
export const POLL_LIVE_MS = 10_000;

/** Runs `text`. `key`, when given, is the Idempotency-Key: a retry of the same statement passes its first one. */
export async function runStatement(ws: string, text: string, compute: string, key?: string): Promise<Statement> {
  return body(
    await api.POST("/api/v1/w/{ws}/statements", {
      params: { path: { ws } },
      body: { text, compute, wait_timeout: 0 },
      ...(key === undefined ? {} : { headers: { "Idempotency-Key": key } }),
    }),
  );
}

export async function cancelStatement(ws: string, statement: string): Promise<Statement> {
  return body(await api.POST("/api/v1/w/{ws}/statements/{statement}:cancel", { params: { path: { ws, statement } } }));
}

export const statementQuery = (ws: string, id: string | undefined, streamLive: () => boolean) => ({
  queryKey: keys.statement(ws, id ?? ""),
  queryFn: async () =>
    body(
      await api.GET("/api/v1/w/{ws}/statements/{statement}", {
        params: { path: { ws, statement: id ?? "" } },
      }),
    ),
  enabled: id !== undefined,
  staleTime: 0,
  // A statement's state never changes on a refocus once it is finished; until then the stream or the poll moves it.
  refetchOnWindowFocus: false,
  refetchInterval: (q: { state: { data?: Statement } }) =>
    isTerminal(q.state.data?.state) ? false : streamLive() ? POLL_LIVE_MS : POLL_DOWN_MS,
  // The engine's verdict is in the body; a call error (404, 401) will not change on a retry.
  retry: false,
});

export const resultQuery = (ws: string, id: string, enabled: boolean) => ({
  queryKey: keys.statementResult(ws, id),
  // Without `download` and with `Accept: application/json` the answer is always the JSON page; the path's other
  // media types (CSV, Parquet) are the browser's download, never read here.
  queryFn: async ({ pageParam }: { pageParam: string | undefined }): Promise<ResultPage> =>
    body(
      await api.GET("/api/v1/w/{ws}/statements/{statement}/result", {
        params: { path: { ws, statement: id }, query: pageParam ? { page_token: pageParam } : {} },
        headers: { Accept: "application/json" },
      }),
    ) as ResultPage,
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: ResultPage) => last.next_page_token ?? undefined,
  enabled,
  // Pages are read once: never again on a refocus, a reconnect or a new subscriber (a page read is metered work on
  // the compute, and an expired result answers 410).
  staleTime: Infinity,
  gcTime: 5 * 60_000,
  refetchOnWindowFocus: false,
  refetchOnReconnect: false,
  retry: false,
});

/** The plan's bytes and files to scan (UI8); a stopped compute answers `{estimate: null}` and is never started. */
export async function estimateStatement(ws: string, text: string, compute: string): Promise<StatementEstimate> {
  return body(
    await api.POST("/api/v1/w/{ws}/statements:estimate", { params: { path: { ws } }, body: { text, compute } }),
  );
}

/**
 * The names that fit at `cursor` and the text's first parse error. A control call: no rows, never starts a compute.
 * A failed call is no completion and no mark, never an error shown.
 */
export async function completeStatement(
  ws: string,
  req: { text: string; cursor: number; compute?: string },
  signal?: AbortSignal,
): Promise<StatementCompletion | null> {
  try {
    return body(await api.POST("/api/v1/w/{ws}/statements:complete", { params: { path: { ws } }, body: req, signal }));
  } catch {
    return null;
  }
}

/**
 * A query's record (GetQuery shape): the SQL editor's Plan tab reads it when the tab opens. The cache holds the
 * served record itself, as the Query page reads it under the same key; this read only views it.
 */
export const queryRecordQuery = (ws: string, id: string | undefined, enabled: boolean) => ({
  queryKey: keys.query(ws, id ?? ""),
  queryFn: () => readRecord(ws, id ?? ""),
  select: (r: QueryRecord) => detailOf(r),
  enabled: enabled && id !== undefined,
  refetchOnWindowFocus: false,
  retry: false,
});
