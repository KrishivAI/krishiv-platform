// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The reports panel's read, apart from `queries.ts` so that pages which only pick a compute do not load it.
import { api, body } from "#lib/api/client.ts";
import { frameKeys as keys } from "#lib/frame-query.ts";

export const computeReportsQuery = (ws: string, compute: string) => ({
  queryKey: keys.computeReports(ws, compute),
  queryFn: async () =>
    body(await api.GET("/api/v1/w/{ws}/computes/{compute}/report-tokens", { params: { path: { ws, compute } } })),
});
