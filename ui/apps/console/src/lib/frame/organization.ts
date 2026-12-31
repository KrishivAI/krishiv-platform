// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization itself: its name stands in the top bar of every page.
import { api, body } from "#lib/api/client.ts";
import { frameKeys as keys } from "#lib/frame-query.ts";

/** The key's second part is the subject type of the organization's own events, so a rename refreshes it. */
export const organizationQuery = () => ({
  queryKey: [...keys.org(), "organization", "one"] as const,
  queryFn: async () => body(await api.GET("/api/v1/org")),
});
