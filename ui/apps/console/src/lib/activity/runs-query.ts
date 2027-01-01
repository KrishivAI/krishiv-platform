// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The read of the runs in Activity. Not in `jobs/queries.ts`: every page of a job would load it.
import { api, body } from "#lib/api/client.ts";
import { jobKeys } from "#lib/jobs/keys.ts";
import { RUN_STATES, runStateView, type Run } from "#lib/jobs/model.ts";
import type { RunPage } from "#lib/jobs/queries.ts";

const PAGE_SIZE = 50;
/** The most the server gives in one answer, and how many such answers are read for each state that goes on. */
const GOING_SIZE = 200;
const GOING_PAGES = 5;

/** The runs of all jobs the person may read, the last queued first, a page at a time, in one state or started one way if asked. */
export const runsQuery = (ws: string, asked: { state?: string; trigger?: string }) => ({
  queryKey: jobKeys.allRuns(ws, asked),
  queryFn: async ({ pageParam }: { pageParam: string | undefined }): Promise<RunPage> =>
    body(
      await api.GET("/api/v1/w/{ws}/runs", {
        params: {
          path: { ws },
          query: { ...asked, page_size: PAGE_SIZE, ...(pageParam ? { page_token: pageParam } : {}) },
        },
      }),
    ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: RunPage) => last.next_page_token ?? undefined,
});

/**
 * The runs that go on, whenever they were queued: the pages above reach one that was queued long ago only late. The
 * server takes one state at a time.
 */
export const goingRunsQuery = (ws: string, asked: { trigger?: string }) => ({
  queryKey: [...jobKeys.allRuns(ws, asked), "going"] as const,
  queryFn: async (): Promise<Run[]> => {
    const ofState = async (state: string): Promise<Run[]> => {
      const items: Run[] = [];
      let token: string | undefined;
      for (let page = 0; page < GOING_PAGES; page++) {
        const read: RunPage = body(
          await api.GET("/api/v1/w/{ws}/runs", {
            params: {
              path: { ws },
              query: { ...asked, state, page_size: GOING_SIZE, ...(token ? { page_token: token } : {}) },
            },
          }),
        );
        items.push(...read.items);
        token = read.next_page_token ?? undefined;
        if (!token) break;
      }
      return items;
    };
    return (await Promise.all(RUN_STATES.filter((s) => runStateView(s).busy).map(ofState))).flat();
  },
});
