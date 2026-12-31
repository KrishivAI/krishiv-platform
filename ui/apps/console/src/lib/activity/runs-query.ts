// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The read of the runs in Activity. Not in `jobs/queries.ts`: every page of a job would load it.
import { api, body } from "#lib/api/client.ts";
import { jobKeys } from "#lib/jobs/keys.ts";
import type { RunPage } from "#lib/jobs/queries.ts";

const PAGE_SIZE = 50;

/** The runs of all jobs the person may read, newest first, a page at a time, in one state or started one way if asked. */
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
