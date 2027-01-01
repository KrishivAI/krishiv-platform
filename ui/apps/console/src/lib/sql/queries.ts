// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The SQL editor's calls (BP4, task HQ1-1): run, the statement's state, its result pages and cancel, all through
// `platformd` until either HQ branch exists. The run asks for no wait (`wait_timeout: 0`), so Cancel has an id
// at once; the state is then read every 2 s until the statement ends.
import { api, body } from "#lib/api/client.ts";
import { keys } from "#lib/query.ts";
import type { ResultPage, Statement } from "./model.ts";
import { isTerminal } from "./statement.ts";

/** The value of a `:name`; `null` is SQL's NULL of that type. */
type Value = { value: string | number | boolean | null; type: string };

/** Read a running statement's state this often. */
export const POLL_MS = 2_000;

/**
 * Runs `text`. `key`, when given, is the Idempotency-Key: a retry of the same statement passes its first one. `tag`,
 * when not blank, is the query's tag. `parameters` are the values of its `:name`s. `readOnly`: the server refuses it
 * when it would change anything.
 */
export async function runStatement(
  ws: string,
  text: string,
  compute: string,
  {
    key,
    tag,
    parameters,
    readOnly = false,
  }: { key?: string; tag?: string | undefined; parameters?: Record<string, Value>; readOnly?: boolean } = {},
): Promise<Statement> {
  const query_tag = tag?.trim();
  const named = parameters && Object.keys(parameters).length > 0;
  return body(
    await api.POST("/api/v1/w/{ws}/statements", {
      params: { path: { ws } },
      body: {
        text,
        compute,
        wait_timeout: 0,
        ...(query_tag ? { query_tag } : {}),
        ...(named ? { parameters } : {}),
        ...(readOnly ? { read_only: true } : {}),
      },
      ...(key === undefined ? {} : { headers: { "Idempotency-Key": key } }),
    }),
  );
}

export async function cancelStatement(ws: string, statement: string): Promise<Statement> {
  return body(await api.POST("/api/v1/w/{ws}/statements/{statement}:cancel", { params: { path: { ws, statement } } }));
}

export const statementQuery = (ws: string, id: string | undefined) => ({
  queryKey: keys.statement(ws, id ?? ""),
  queryFn: async () =>
    body(
      await api.GET("/api/v1/w/{ws}/statements/{statement}", {
        params: { path: { ws, statement: id ?? "" } },
      }),
    ),
  enabled: id !== undefined,
  staleTime: 0,
  // A statement's state never changes on a refocus once it is finished; until then the poll moves it.
  refetchOnWindowFocus: false,
  refetchInterval: (q: { state: { data?: Statement } }) => (isTerminal(q.state.data?.state) ? false : POLL_MS),
  // The engine's verdict is in the body; a call error (404, 401) will not change on a retry.
  retry: false,
});

export const resultQuery = (ws: string, id: string, enabled: boolean) => ({
  queryKey: keys.statementResult(ws, id),
  // With `Accept: application/json` the answer is always the JSON page.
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
