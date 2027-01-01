// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Schedule page's query, on its own so the other jobs pages do not load it.
import { api, body } from "#lib/api/client.ts";
import { jobKeys } from "#lib/jobs/keys.ts";
import type { JobFire } from "./model.ts";
import { orRefused, type PageOf } from "./refused.ts";

export type FirePage = { items: JobFire[]; next_page_token?: string | null };

/** All the jobs' fires between two instants, 1,000 at a time: the Schedule page's week. A `from` in the past is now. */
export const weekFiresQuery = (ws: string, from: string, to: string) => ({
  queryKey: [...jobKeys.jobFires(ws), from, to] as const,
  queryFn: ({ pageParam, ...of }: PageOf): Promise<FirePage> =>
    orRefused(of, ws, async () =>
      body(
        await api.GET("/api/v1/w/{ws}/jobs/fires", {
          params: {
            path: { ws },
            query: { from, to, page_size: 1000, ...(pageParam ? { page_token: pageParam } : {}) },
          },
        }),
      ),
    ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: FirePage) => last.next_page_token ?? undefined,
  staleTime: 60_000,
  // A busy week is a dozen pages, and they change only when a job is edited: not read again at every focus.
  refetchOnWindowFocus: false,
});
