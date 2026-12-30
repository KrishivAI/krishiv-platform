// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The schedule form's query, on its own so New job does not load the reads of the other jobs pages.
import { api, body } from "#lib/api/client.ts";
import { jobKeys } from "#lib/jobs/keys.ts";

/** The next five fires of a schedule not saved yet, from the server's own cron evaluator. */
export const firePreviewQuery = (ws: string, expression: string, zone: string) => ({
  queryKey: jobKeys.firePreview(ws, expression, zone),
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
