// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Jobs pages' reads: the job list a page at a time. `run.state`
// events refresh it through the `job` root once the stream carries them.
import { api, body } from "#lib/api/client.ts";
import { keys } from "#lib/query.ts";
import type { Attempt, Job, JobFire, JobVersion, Run } from "./model.ts";

const PAGE_SIZE = 50;

export type JobPage = { items: Job[]; next_page_token?: string | null };

/** The job list, or only the failing jobs (`failing=`: the last run failed or timed out), a page at a time. */
export const jobsQuery = (ws: string, failing: boolean) => ({
  queryKey: [...keys.jobs(ws), { failing }] as const,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }): Promise<JobPage> =>
    body(
      await api.GET("/api/v1/w/{ws}/jobs", {
        params: {
          path: { ws },
          query: {
            page_size: PAGE_SIZE,
            ...(failing ? { failing: true } : {}),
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

export const jobQuery = (ws: string, job: string) => ({
  queryKey: keys.job(ws, job),
  queryFn: async (): Promise<Job> =>
    body(await api.GET("/api/v1/w/{ws}/jobs/{job}", { params: { path: { ws, job } } })),
  retry: false,
});

/** A job's runs (`job` is its id: the server takes no name here), newest first, a page at a time; read again while one of them still moves. */
export const jobRunsQuery = (ws: string, job: string) => ({
  queryKey: keys.jobRuns(ws, job),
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
  queryKey: keys.jobVersions(ws, job),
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

/** One version of a job by its number, or `null` when the job no longer lists it; a version never changes. */
export const jobVersionQuery = (ws: string, job: string, n: number, enabled: boolean) => ({
  queryKey: keys.jobVersion(ws, job, n),
  queryFn: async (): Promise<JobVersion | null> => {
    let token: string | null | undefined;
    do {
      const query = { page_size: 1000, ...(token ? { page_token: token } : {}) };
      const page = body(await api.GET("/api/v1/w/{ws}/jobs/{job}/versions", { params: { path: { ws, job }, query } }));
      const found = page.items.find((v) => v.number === n);
      if (found) return found;
      token = page.next_page_token;
    } while (token);
    return null;
  },
  enabled,
  staleTime: Infinity,
});

export const runQuery = (ws: string, run: string) => ({
  queryKey: keys.run(ws, run),
  queryFn: async (): Promise<Run> =>
    body(await api.GET("/api/v1/w/{ws}/runs/{run}", { params: { path: { ws, run } } })),
  retry: false,
});

/** Two runs side by side: what differs in their parameters and definitions, and each task's last attempt in both. */
export const comparisonQuery = (ws: string, a: string, b: string) => ({
  queryKey: keys.runComparison(ws, a, b),
  queryFn: async () =>
    body(
      await api.GET("/api/v1/w/{ws}/runs/{run}/comparison", {
        params: { path: { ws, run: a }, query: { with: b } },
      }),
    ),
  retry: false,
});

/** All of a run's attempts: the newest repair pass comes last, so a cut list would miss what failed now. */
export const runTasksQuery = (ws: string, run: string) => ({
  queryKey: keys.runTasks(ws, run),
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

/** The farthest the server lists fires ahead (`KRISHIV_JOB_FIRES_RANGE_INVALID` past it). */
export const FIRES_DAYS = 31;

/**
 * The coming fires from now to 31 days on (`GET …/jobs/fires`): the first 1,000 of all the jobs' for the list,
 * or one job's first. `complete` says the answer had no next page, so a job with none has no fire in the range.
 */
export const jobFiresQuery = (ws: string, job?: string) => ({
  queryKey: keys.jobFires(ws, job),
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

export type FirePage = { items: JobFire[]; next_page_token?: string | null };

/** All the jobs' fires between two instants, 1,000 at a time: the Schedule page's week. A `from` in the past is now. */
export const weekFiresQuery = (ws: string, from: string, to: string) => ({
  queryKey: [...keys.jobFires(ws), from, to] as const,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }): Promise<FirePage> =>
    body(
      await api.GET("/api/v1/w/{ws}/jobs/fires", {
        params: {
          path: { ws },
          query: { from, to, page_size: 1000, ...(pageParam ? { page_token: pageParam } : {}) },
        },
      }),
    ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: FirePage) => last.next_page_token ?? undefined,
  staleTime: 60_000,
  // A busy week is a dozen pages, and they change only when a job is edited: not read again at every focus.
  refetchOnWindowFocus: false,
});

/** The next five fires of a schedule not saved yet, from the server's own cron evaluator. */
export const firePreviewQuery = (ws: string, expression: string, zone: string) => ({
  queryKey: keys.firePreview(ws, expression, zone),
  queryFn: async () =>
    body(
      await api.GET("/api/v1/w/{ws}/jobs/fires/preview", {
        params: { path: { ws }, query: { expression, time_zone: zone, count: 5 } },
      }),
    ),
  enabled: expression.trim() !== "",
  retry: false,
  staleTime: 60_000,
});
