// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The two health pages' reads, again every 30 s while the page is visible: a workspace's (Monitoring) and the install's
// (System health, organization administrators only). Neither answer has a person's name in it.
import { api, body } from "#lib/api/client.ts";
import { keys } from "#lib/query.ts";
import { POLL_MS } from "./model.ts";

export const healthQuery = (ws: string) => ({
  queryKey: keys.health(ws),
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/health", { params: { path: { ws } } })),
  staleTime: 0,
  refetchInterval: POLL_MS,
});

export const systemHealthQuery = () => ({
  queryKey: keys.systemHealth(),
  queryFn: async () => body(await api.GET("/api/v1/org/system/health")),
  staleTime: 0,
  refetchInterval: POLL_MS,
});
