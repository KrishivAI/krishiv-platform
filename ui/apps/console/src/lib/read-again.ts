// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A page that could not be read because the server or the network failed gets better by itself: what failed is asked for
// again every 15 seconds while the page is visible. The page keeps saying what failed until an answer is there, so it
// does not flicker and a button on it keeps the focus.
import type { Query, QueryClient, QueryFunction } from "@tanstack/svelte-query";
import { ApiError } from "./api/client";

export const READ_AGAIN_MS = 15_000;

/** Whether `query` failed in a way that another try may mend, and may be sent without the person asking for it. */
export function mayReadAgain(query: Query, now: number): boolean {
  const { error, status, fetchStatus, errorUpdatedAt } = query.state;
  if (status !== "error" || fetchStatus !== "idle" || !query.isActive()) return false;
  if (error instanceof ApiError) {
    if (error.status < 500) return false;
    // The server said how long to wait.
    if (now < errorUpdatedAt + (error.retryAfterSeconds ?? 0) * 1000) return false;
  }
  // Reads that start work or are recorded (a dashboard's run, a page of results, an audit trail) turn this off.
  return (query.options as { refetchOnReconnect?: unknown }).refetchOnReconnect !== false;
}

/** Asks as the query would, once, without a sign of it on the page. */
async function answers(client: QueryClient, query: Query): Promise<boolean> {
  const { queryFn, initialPageParam } = query.options as { queryFn?: QueryFunction; initialPageParam?: unknown };
  if (typeof queryFn !== "function") return true;
  try {
    await queryFn({
      client,
      queryKey: query.queryKey,
      signal: new AbortController().signal,
      meta: query.meta,
      pageParam: initialPageParam,
      direction: "forward",
    } as Parameters<QueryFunction>[0]);
    return true;
  } catch (error) {
    // Another kind of answer (signed out, not allowed, gone) is for the page to show.
    return error instanceof ApiError && error.status < 500;
  }
}

/** Starts it; the answer ends it. */
export function readAgain(client: QueryClient): () => void {
  const asking = new Set<string>();
  const timer = setInterval(() => {
    if (document.visibilityState !== "visible") return;
    const now = Date.now();
    for (const query of client.getQueryCache().getAll()) {
      if (asking.has(query.queryHash) || !mayReadAgain(query, now)) continue;
      asking.add(query.queryHash);
      void answers(client, query)
        .then((yes) =>
          // Not when the page was left, or the person tried again, in the meantime.
          yes && mayReadAgain(query, Date.now())
            ? client.refetchQueries({ queryKey: query.queryKey, exact: true }, { cancelRefetch: false })
            : undefined,
        )
        .finally(() => asking.delete(query.queryHash));
    }
  }, READ_AGAIN_MS);
  return () => clearInterval(timer);
}
