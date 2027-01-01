// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A `403` to a read of jobs or runs: the person may not read the workspace any more, so nothing read before stays.
import type { Query, QueryClient } from "@tanstack/svelte-query";
import { ApiError } from "#lib/api/client.ts";
import { resetEach } from "#lib/queries/reset.ts";

/** What a list's read is given. */
export type PageOf = {
  client: QueryClient;
  queryKey: readonly unknown[];
  signal: AbortSignal;
  pageParam: string | undefined;
};

/** When all that was read of a workspace was last forgotten. */
const forgot = new WeakMap<QueryClient, Map<string, number>>();
const AGAIN_MS = 30_000;

/** Forgets what was read of the workspace's jobs and runs, also by a read on its way, which may be from before. What a
 *  page still shows of it is asked for again. `had`: the refused read had an answer before. One that had none can be
 *  asked each time what may still be read is shown, so that is then hidden only once in a while, else it would be
 *  asked for without end: in between it is asked for again where it stands. */
export function forgetAll(client: QueryClient, ws: string, had: boolean): void {
  const all = ["w", ws, "run"];
  const read = { queryKey: all, predicate: (q: Query) => q.state.data != null };
  const last = forgot.get(client) ?? new Map<string, number>();
  const hide = had || !(Math.abs(Date.now() - (last.get(ws) ?? -Infinity)) < AGAIN_MS);
  const coming = (q: Query) => q.state.data === undefined && q.state.fetchStatus !== "idle";
  resetEach(client, { queryKey: all, predicate: (q) => coming(q) || (hide && read.predicate(q)) });
  if (hide) forgot.set(client, last.set(ws, Date.now()));
  else {
    client.removeQueries({ ...read, type: "inactive" });
    void client.invalidateQueries(read);
  }
}

/** A list's read. */
export async function orRefused<T>(of: Omit<PageOf, "pageParam">, ws: string, read: () => Promise<T>): Promise<T> {
  try {
    return await read();
  } catch (error) {
    // `signal` is looked at only here: a read that has looked at it stops when its page is left.
    if (error instanceof ApiError && error.status === 403 && !of.signal.aborted) {
      const had = of.client.getQueryData(of.queryKey) !== undefined;
      // Once this read has ended: it would else be one on its way, and two lists would send each other anew for good.
      setTimeout(() => forgetAll(of.client, ws, had));
    }
    throw error;
  }
}
