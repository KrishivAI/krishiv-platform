// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the present month is expected to cost. Only an admin of the workspace may read it.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { usageKeys } from "./keys.ts";

export type UsageForecast = components["schemas"]["UsageForecast"];

export const forecastQuery = (ws: string) => ({
  queryKey: usageKeys.forecast(ws),
  queryFn: async (): Promise<UsageForecast> =>
    body(await api.GET("/api/v1/w/{ws}/usage/forecast", { params: { path: { ws } } })),
});
