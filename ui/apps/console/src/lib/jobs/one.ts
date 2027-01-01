// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// One job or run read on its own, and what a change of it does to what was read before. Apart from the lists'
// reads (`queries.ts`), so the page that changes a job does not load these.
import type { Query, QueryClient } from "@tanstack/svelte-query";
import { api, ApiError, body } from "#lib/api/client.ts";
import { jobKeys } from "#lib/jobs/keys.ts";
import type { Job, Run } from "./model.ts";

/** A read whose 404 or 403 also takes away what was read before: its data is then `null`, and stays so through a later
 *  answer that is no read (a 503) until one succeeds. Not when a newer read took its place meanwhile. */
const orGone =
  <T extends { id: string }>(ws: string, at: string, read: () => Promise<T>) =>
  async (of: { client: QueryClient; queryKey: readonly unknown[]; signal: AbortSignal }): Promise<T | null> => {
    try {
      return await read();
    } catch (error) {
      // `signal` is looked at only here: a read that has looked at it stops when its page is left.
      if (error instanceof ApiError && [403, 404].includes(error.status) && !of.signal.aborted) {
        const { client } = of;
        const before = client.getQueryData<T | null>(of.queryKey);
        client.setQueryData(of.queryKey, null);
        // Nor do the lists read before show it, nor a job's other address; after a 403 nothing of the workspace does.
        // When that part cannot be loaded, all of it is read anew.
        void import("#lib/jobs/unlist.ts")
          .then((m) => () => {
            if (error.status === 403) m.forgetAll(client, ws, before !== null, of.queryKey);
            else void m.unlist(client, ws, at, before?.id);
          })
          .catch(() => () => {
            void client.resetQueries({
              queryKey: ["w", ws, "run"],
              predicate: ({ state }) => state.data != null || state.fetchStatus !== "idle",
            });
          })
          // Once this read has ended: it would else be one on its way, and be sent anew for good.
          .then((act) => setTimeout(act));
      }
      throw error;
    }
  };

/** After job `id` was changed: what was read before by another address than `kept` (its id, a name it has or had) is not
 *  shown again, and a read on its way is sent anew. Such an address can be another job's by now. What a page shows of
 *  another job stays while it is read again, and so does a read's word that a job is gone. */
export async function forgetOthers(client: QueryClient, ws: string, id: string, kept: string): Promise<void> {
  const others = (stays: boolean) => ({
    queryKey: jobKeys.eachJob(ws),
    predicate: (q: Query) => {
      const job = q.state.data as Job | null | undefined;
      const keeps = job === null || (job !== undefined && job.id !== id && q.isActive());
      // An id is never another job's.
      return q.queryKey[5] !== kept && keeps === stays && !(keeps && q.queryKey[5] === job?.id);
    },
  });
  void client.resetQueries(others(false));
  await client.cancelQueries(others(true));
  await client.invalidateQueries(others(true));
}

/** Reads a job that was just saved. What was read before the save is gone after it, also when this read fails. */
export async function readSaved(client: QueryClient, ws: string, id: string): Promise<Job | null | undefined> {
  const read = jobQuery(ws, id);
  void client.invalidateQueries({ queryKey: jobKeys.jobVersions(ws, id) });
  await client.cancelQueries(read);
  const now = await client.fetchQuery({ ...read, staleTime: 0 }).catch(() => undefined);
  if (!now && client.getQueryData(read.queryKey)) void client.resetQueries(read);
  return now;
}

export const jobQuery = (ws: string, job: string) => ({
  queryKey: jobKeys.job(ws, job),
  queryFn: orGone<Job>(ws, job, async () =>
    body(await api.GET("/api/v1/w/{ws}/jobs/{job}", { params: { path: { ws, job } } })),
  ),
  retry: false,
});

export const runQuery = (ws: string, run: string) => ({
  queryKey: jobKeys.run(ws, run),
  queryFn: orGone<Run>(ws, run, async () =>
    body(await api.GET("/api/v1/w/{ws}/runs/{run}", { params: { path: { ws, run } } })),
  ),
  retry: false,
});
