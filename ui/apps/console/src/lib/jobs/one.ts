// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// One job or run read on its own, and what an action on it does to what was read before. Apart from the lists'
// reads (`queries.ts`), so the page that changes a job does not load these.
import type { QueryClient } from "@tanstack/svelte-query";
import { api, ApiError, body } from "#lib/api/client.ts";
import { jobKeys } from "#lib/jobs/keys.ts";
import type { Job, Run } from "./model.ts";

/** A read whose 404 also takes away what was read before: its data is then `null`, and stays so through a later answer
 *  that is no read (a 503) until one succeeds. Not when a newer read took its place meanwhile. */
const orGone =
  <T>(read: () => Promise<T>) =>
  async (of: { client: QueryClient; queryKey: readonly unknown[]; signal: AbortSignal }): Promise<T | null> => {
    try {
      return await read();
    } catch (error) {
      // `signal` is looked at only here: a read that has looked at it stops when its page is left.
      if (error instanceof ApiError && error.status === 404 && !of.signal.aborted)
        of.client.setQueryData(of.queryKey, null);
      throw error;
    }
  };

/** The answer to an action on a job or run, put where it is read. Not after a read that said it is gone (`orGone`): the
 *  action was before that. Nor over another one that has its name by now. It is no read: what was due to be read again stays due. */
export const keepAnswer = <T extends { id: string }>(client: QueryClient, key: readonly unknown[], done: T) =>
  client.setQueryData(
    key,
    (now: T | null | undefined) => (now === null || (now && now.id !== done.id) ? undefined : done),
    { updatedAt: client.getQueryState(key)?.dataUpdatedAt },
  );

/** After job `id` was changed: what was read before by another address than `kept` (its id, a name it has or had) is not
 *  shown again. Such an address can be another job's by now. */
export const forgetOthers = (client: QueryClient, ws: string, id: string, kept: string) =>
  client.resetQueries({
    queryKey: jobKeys.eachJob(ws),
    predicate: (q) => q.queryKey[5] !== kept && (!q.isActive() || (q.state.data as Job | null | undefined)?.id === id),
  });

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
  queryFn: orGone<Job>(async () => body(await api.GET("/api/v1/w/{ws}/jobs/{job}", { params: { path: { ws, job } } }))),
  retry: false,
});

export const runQuery = (ws: string, run: string) => ({
  queryKey: jobKeys.run(ws, run),
  queryFn: orGone<Run>(async () => body(await api.GET("/api/v1/w/{ws}/runs/{run}", { params: { path: { ws, run } } }))),
  retry: false,
});
