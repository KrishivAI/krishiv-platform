// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The two health pages' reads, again every 30 s while the page is visible: a workspace's (Monitoring) and the install's
// (System health, organization administrators only). Neither answer has a person's name in it.
import { api, body } from "#lib/api/client.ts";
import { keys } from "#lib/query.ts";

/** How often the page reads again while it is visible. A stopped compute must show within a minute, and the server's
 * answer is up to 10 s old. */
export const POLL_MS = 30_000;

/** How many weeks of failures are read. Here and not in coverage.ts, whose words only the Health page needs. */
export const WEEKS = 4;

export const healthQuery = (ws: string) => ({
  queryKey: keys.health(ws),
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/health", { params: { path: { ws } } })),
  staleTime: 0,
  refetchInterval: POLL_MS,
});

/** Failures by cause, by week: read when the page opens, and at most once a minute. Weekly counts need no polling. */
export const failureCausesQuery = (ws: string) => ({
  queryKey: keys.failureCauses(ws),
  queryFn: async () =>
    body(await api.GET("/api/v1/w/{ws}/failure-causes", { params: { path: { ws }, query: { weeks: String(WEEKS) } } })),
  staleTime: 60_000,
});

export const systemHealthQuery = () => ({
  queryKey: keys.systemHealth(),
  queryFn: async () => body(await api.GET("/api/v1/org/system/health")),
  staleTime: 0,
  refetchInterval: POLL_MS,
});
