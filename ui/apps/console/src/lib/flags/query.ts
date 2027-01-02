// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's feature flags as the server has them; apart from `model.ts`, for the settings, which only ask
// whether there are any.
import { api, body } from "#lib/api/client.ts";
import { keys } from "#lib/query.ts";

export const flagsQuery = () => ({
  queryKey: keys.flags(),
  queryFn: async () => body(await api.GET("/api/v1/org/flags")).items,
});
