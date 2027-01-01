// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A page that could not be read because the server or the network failed gets better by itself: what failed is asked for
// again every 15 seconds while the page is visible. The page keeps saying what failed until an answer is there, so it
// does not flicker and a button on it keeps the focus.
import type { Query, QueryClient, QueryFunction } from "@tanstack/svelte-query";
import { ApiError } from "./api/client";

export const READ_AGAIN_MS = 15_000;

/** Whether another try may mend it: the server or the network failed, or the server asked to wait. */
const passes = (error: unknown): boolean => !(error instanceof ApiError) || error.status >= 500 || error.status === 429;

/** How long the server asked to wait. */
const waitMs = (error: unknown): number => (error instanceof ApiError ? (error.retryAfterSeconds ?? 0) * 1000 : 0);

/** Whether `query` failed in a way that another try may mend, and may be sent without the person asking for it. */
export function mayReadAgain(query: Query, now: number): boolean {
  const { error, status, fetchStatus, fetchMeta, errorUpdatedAt } = query.state;
  if (status !== "error" || fetchStatus !== "idle" || !query.isActive()) return false;
  if (!passes(error) || now < errorUpdatedAt + waitMs(error)) return false;
  // The next page of a list failed: reading the pages that are there would only take its message away.
  if (fetchMeta?.fetchMore) return false;
  // Reads that start work or are recorded (a dashboard's run, a page of results, an audit trail) turn this off.
  return (query.options as { refetchOnReconnect?: unknown }).refetchOnReconnect !== false;
}

/** Asks as the query would, once, without a sign of it on the page. Throws what the server or the network said. */
async function ask(client: QueryClient, query: Query): Promise<void> {
  const { queryFn, initialPageParam } = query.options as { queryFn?: QueryFunction; initialPageParam?: unknown };
  if (typeof queryFn !== "function") return;
  await queryFn({
    client,
    queryKey: query.queryKey,
    signal: new AbortController().signal,
    meta: query.meta,
    pageParam: initialPageParam,
    direction: "forward",
  } as Parameters<QueryFunction>[0]);
}

/** Starts it; the answer ends it. */
export function readAgain(client: QueryClient): () => void {
  const cache = client.getQueryCache();
  const asking = new Set<string>();
  /** Until when the server asked to wait, by the last try of each. */
  const waits = new WeakMap<Query, number>();

  async function tryOnce(query: Query): Promise<void> {
    try {
      await ask(client, query);
    } catch (error) {
      if (passes(error)) {
        waits.set(query, Date.now() + waitMs(error));
        return;
      }
      // Another kind of answer (signed out, not allowed, gone) is the answer: it is not asked for a second time.
      // A read that takes away what is gone has set its data to `null`, which made it a success.
      const { data, status, fetchStatus } = query.state;
      if (mayReadAgain(query, Date.now()) || (data === null && status === "success" && fetchStatus === "idle"))
        query.setState({ status: "error", error: error as Error, errorUpdatedAt: Date.now() });
      cache.config.onError?.(error as Error, query as unknown as Query<unknown, unknown, unknown>);
      return;
    }
    // Not when the page was left, or the person tried again, in the meantime.
    if (mayReadAgain(query, Date.now()))
      await client.refetchQueries({ queryKey: query.queryKey, exact: true }, { cancelRefetch: false });
  }

  const timer = setInterval(() => {
    if (document.visibilityState !== "visible") return;
    const now = Date.now();
    for (const query of cache.getAll()) {
      if (asking.has(query.queryHash) || now < (waits.get(query) ?? 0) || !mayReadAgain(query, now)) continue;
      asking.add(query.queryHash);
      void tryOnce(query).finally(() => asking.delete(query.queryHash));
    }
  }, READ_AGAIN_MS);
  return () => clearInterval(timer);
}
