// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The sizes a compute can have, as query options. A file of its own: the policies page needs nothing else of
// `queries.ts` and stays inside its size budget (U5).
import { api, body } from "#lib/api/client.ts";
import { frameKeys as keys } from "#lib/frame-query.ts";

export const computeSizesQuery = (ws: string) => ({
  queryKey: keys.computeSizes(ws),
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/compute-sizes", { params: { path: { ws } } })),
  staleTime: 5 * 60_000, // install set-up, read from platformd.toml at start
});
