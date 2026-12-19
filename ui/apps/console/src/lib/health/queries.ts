// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Monitoring page's read (served `GET …/health`): again every 30 s while the page is visible. The answer is the
// same for every member and has no names in it.
import { api, body } from "#lib/api/client.ts";
import { keys } from "#lib/query.ts";
import { POLL_MS } from "./model.ts";

export const healthQuery = (ws: string) => ({
  queryKey: keys.health(ws),
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/health", { params: { path: { ws } } })),
  staleTime: 0,
  refetchInterval: POLL_MS,
});
