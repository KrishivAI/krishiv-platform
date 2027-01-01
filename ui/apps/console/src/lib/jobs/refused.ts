// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A `403` to a read of jobs or runs: the person may not read the workspace any more, so nothing read before stays.
import { hashKey, type Query, type QueryClient } from "@tanstack/svelte-query";
import { ApiError } from "#lib/api/client.ts";
import { jobKeys } from "#lib/jobs/keys.ts";
import { resetEach } from "#lib/queries/reset.ts";

/** What a list's read is given. */
export type PageOf = {
  client: QueryClient;
  queryKey: readonly unknown[];
  signal: AbortSignal;
  pageParam: string | undefined;
};

/** When all that was read was last forgotten for a refused read, by its key. */
const forgot = new WeakMap<QueryClient, Map<string, number>>();
const AGAIN_MS = 30_000;

/** Sends anew each read under `key` that is on its way where one before it was refused (`null`): its answer may be from
 *  before. It stays refused until then. */
export function againGone(client: QueryClient, key: readonly unknown[]): void {
  const on = client.getQueryCache().findAll({
    queryKey: key,
    predicate: ({ state }) => state.data === null && state.fetchStatus !== "idle",
  });
  const these = { predicate: (q: Query) => on.includes(q) };
  void client.cancelQueries(these).then(() => client.invalidateQueries(these));
}

/** Forgets what was read of the workspace's jobs and runs, also by a read on its way, which may be from before. What a
 *  page still shows of it is asked for again. `had`: the refused read had an answer before. One that had none can be
 *  asked each time what may still be read is shown, so the same one (`refused`, its key) hides that only once in a
 *  while, else it would be asked for without end: in between it is asked for again where it stands, and stays if that
 *  succeeds. */
export function forgetAll(client: QueryClient, ws: string, had: boolean, refused: readonly unknown[]): void {
  const all = ["w", ws, "run"];
  const read = { queryKey: all, predicate: (q: Query) => q.state.data != null };
  const last = forgot.get(client) ?? new Map<string, number>();
  const by = hashKey(refused);
  const hide = had || !(Math.abs(Date.now() - (last.get(by) ?? -Infinity)) < AGAIN_MS);
  const coming = (q: Query) => q.state.data === undefined && q.state.fetchStatus !== "idle";
  againGone(client, all);
  // A job that a page shows is refused like by its own `403`, and not only to be read anew as after a change of it.
  const jobs = jobKeys.eachJob(ws).join();
  const take = (predicate: (q: Query) => boolean) =>
    resetEach(client, { queryKey: all, predicate }, (q) => {
      if (q.isActive() && q.queryKey.slice(0, 5).join() === jobs) q.setState({ data: null });
    });
  take((q) => coming(q) || (hide && read.predicate(q)));
  if (hide) forgot.set(client, last.set(by, Date.now()));
  else {
    client.removeQueries({ ...read, type: "inactive" });
    // One that could not be read now (a 503) may be refused too: it does not stay.
    const unread = (q: Query) => read.predicate(q) && q.state.isInvalidated && q.state.fetchStatus === "idle";
    // Each by itself: one that is not answered does not keep another's from going.
    for (const one of client.getQueryCache().findAll(read))
      void client.invalidateQueries({ predicate: (q) => q === one }).then(() => take((q) => q === one && unread(q)));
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
      setTimeout(() => forgetAll(of.client, ws, had, of.queryKey));
    }
    throw error;
  }
}
