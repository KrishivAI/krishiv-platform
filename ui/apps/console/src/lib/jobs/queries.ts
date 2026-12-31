// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Jobs pages' reads: the job list a page at a time.
import type { QueryClient } from "@tanstack/svelte-query";
import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
import { jobKeys, moves } from "#lib/jobs/keys.ts";
import type { LogOf } from "./log.ts";
import type { Attempt, Job, JobFilters, JobFire, JobVersion, Run } from "./model.ts";

const PAGE_SIZE = 50;

export type JobPage = { items: Job[]; next_page_token?: string | null };

/** The job list, a page at a time: names that start with `q`, only the failing jobs (the last run failed or timed out),
 *  only the jobs set to run on exactly `compute`, or only the person's own. A page that shows the last runs reads it again with
 *  `whileMoving`. */
export const jobsQuery = (
  ws: string,
  { q, failing, compute, mine }: JobFilters = { q: "", failing: false, compute: "", mine: false },
) => ({
  queryKey: [...jobKeys.jobs(ws), { q, failing, compute, mine }] as const,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }): Promise<JobPage> =>
    body(
      await api.GET("/api/v1/w/{ws}/jobs", {
        params: {
          path: { ws },
          query: {
            page_size: PAGE_SIZE,
            ...(q ? { q } : {}),
            ...(failing ? { failing: true } : {}),
            ...(compute ? { compute } : {}),
            ...(mine ? { owner: "me" } : {}),
            ...(pageParam ? { page_token: pageParam } : {}),
          },
        },
      }),
    ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: JobPage) => last.next_page_token ?? undefined,
});

export type VersionPage = { items: JobVersion[]; next_page_token?: string | null };
export type RunPage = { items: Run[]; next_page_token?: string | null };

/** A read whose 404 also takes away what was read before: its data is then `null`, and stays so through a later answer
 *  that is no read (a 503) until one succeeds. */
const orGone =
  <T>(read: () => Promise<T>) =>
  async (of: { client: QueryClient; queryKey: readonly unknown[] }): Promise<T | null> => {
    try {
      return await read();
    } catch (error) {
      if (error instanceof ApiError && error.status === 404) of.client.setQueryData(of.queryKey, null);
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

export const jobQuery = (ws: string, job: string) => ({
  queryKey: jobKeys.job(ws, job),
  queryFn: orGone<Job>(async () => body(await api.GET("/api/v1/w/{ws}/jobs/{job}", { params: { path: { ws, job } } }))),
  retry: false,
});

/** A job's runs (`job` is its id: the server takes no name here), newest first, a page at a time; read again while one of them still moves. */
export const jobRunsQuery = (ws: string, job: string) => ({
  queryKey: jobKeys.jobRuns(ws, job),
  queryFn: async ({ pageParam }: { pageParam: string | undefined }): Promise<RunPage> =>
    body(
      await api.GET("/api/v1/w/{ws}/runs", {
        params: {
          path: { ws },
          query: { job, page_size: PAGE_SIZE, ...(pageParam ? { page_token: pageParam } : {}) },
        },
      }),
    ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: RunPage) => last.next_page_token ?? undefined,
});

export const jobVersionsQuery = (ws: string, job: string, enabled: boolean) => ({
  queryKey: jobKeys.jobVersions(ws, job),
  queryFn: async ({ pageParam }: { pageParam: string | undefined }): Promise<VersionPage> =>
    body(
      await api.GET("/api/v1/w/{ws}/jobs/{job}/versions", {
        params: {
          path: { ws, job },
          query: { page_size: PAGE_SIZE, ...(pageParam ? { page_token: pageParam } : {}) },
        },
      }),
    ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: VersionPage) => last.next_page_token ?? undefined,
  enabled,
});

export const runQuery = (ws: string, run: string) => ({
  queryKey: jobKeys.run(ws, run),
  queryFn: orGone<Run>(async () => body(await api.GET("/api/v1/w/{ws}/runs/{run}", { params: { path: { ws, run } } }))),
  retry: false,
});

/** All of a run's attempts: the newest repair pass comes last, so a cut list would miss what failed now. The run and its
 *  attempts are read apart, so they are read anew when the run, as `of` says, has ended or is repaired: under a key of
 *  its own, as a read that began before that may still be on its way. Until then those read before it stay. */
export const runTasksQuery = (ws: string, run: string, of: Pick<Run, "state" | "repair_pass"> | undefined) => ({
  queryKey: [...jobKeys.runTasks(ws, run), of && `${of.repair_pass} ${moves(of.state) ? "busy" : "ended"}`],
  placeholderData: (before: Attempt[] | undefined, query: { queryKey: readonly unknown[] } | undefined) =>
    query?.queryKey[4] === run ? before : undefined,
  queryFn: async (): Promise<Attempt[]> => {
    const all: Attempt[] = [];
    let token: string | null | undefined;
    do {
      const query = { page_size: 1000, ...(token ? { page_token: token } : {}) };
      const page = body(await api.GET("/api/v1/w/{ws}/runs/{run}/tasks", { params: { path: { ws, run }, query } }));
      all.push(...page.items);
      token = page.next_page_token;
    } while (token);
    return all;
  },
});

/** What an attempt of a SQL task kept of its last result. The columns and rows come only with `rows`, and only to the
 *  principal the attempt ran as. Each such read is audited, and the answer for an ended attempt does not change, so it
 *  is read once. */
export const taskOutputQuery = (of: LogOf, rows: boolean) => ({
  queryKey: jobKeys.taskOutput(of.ws, of.run, { task: of.task, pass: of.pass, attempt: of.attempt, rows }),
  queryFn: async () =>
    body(
      await api.GET("/api/v1/w/{ws}/runs/{run}/tasks/{task_key}/output", {
        params: {
          path: { ws: of.ws, run: of.run, task_key: of.task },
          query: { pass: String(of.pass), attempt: String(of.attempt), ...(rows ? {} : { rows: "false" }) },
        },
      }),
    ),
  retry: false,
  staleTime: Infinity,
});

/** The farthest the server lists fires ahead (`KRISHIV_JOB_FIRES_RANGE_INVALID` past it). */
export const FIRES_DAYS = 31;

/**
 * The coming fires from now to 31 days on (`GET …/jobs/fires`): the first 1,000 of all the jobs' for the list,
 * or one job's first. `complete` says the answer had no next page, so a job with none has no fire in the range.
 */
export const jobFiresQuery = (ws: string, job?: string) => ({
  queryKey: jobKeys.jobFires(ws, job),
  queryFn: async (): Promise<{ fires: JobFire[]; complete: boolean }> => {
    const from = new Date();
    const to = new Date(from.getTime() + FIRES_DAYS * 86_400_000);
    const page = body(
      await api.GET("/api/v1/w/{ws}/jobs/fires", {
        params: {
          path: { ws },
          query: {
            from: from.toISOString(),
            to: to.toISOString(),
            ...(job ? { job, page_size: 1 } : { page_size: 1000 }),
          },
        },
      }),
    );
    return { fires: page.items, complete: !page.next_page_token };
  },
  staleTime: 60_000,
});

/** Deletes a job with its versions and schedules; its runs stay. Refused (409) while a run is active. */
export async function deleteJob(ws: string, job: Pick<Job, "id" | "version">): Promise<void> {
  await api.DELETE("/api/v1/w/{ws}/jobs/{job}", {
    params: { path: { ws, job: job.id }, header: ifMatch(job.version) },
  });
}
