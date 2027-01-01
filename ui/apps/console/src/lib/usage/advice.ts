// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the server works out from a workspace's use, for its admins: the month's expected cost, and the computes whose
// size looks wrong.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { usageKeys } from "./keys.ts";

export type ComputeSizeAdvice = components["schemas"]["ComputeSizeAdvice"];

export const forecastQuery = (ws: string) => ({
  queryKey: usageKeys.forecast(ws),
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/usage/forecast", { params: { path: { ws } } })),
});

export const sizeAdviceQuery = (ws: string) => ({
  queryKey: usageKeys.sizeAdvice(ws),
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/usage/size-advice", { params: { path: { ws } } })),
});
