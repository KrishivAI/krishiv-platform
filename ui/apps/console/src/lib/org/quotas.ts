// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's quotas, for the Admin area: the read, and a limit as the field shows it and as it was typed.
import { api, body } from "#lib/api/client.ts";
import { keys } from "#lib/query.ts";

/** The key's second part is the subject of `organization_quota.set`, so a change of the quotas refreshes the read. */
export const quotasQuery = () => ({
  queryKey: [...keys.org(), "organization_quota", "one"] as const,
  queryFn: async () => body(await api.GET("/api/v1/org/quotas")),
});

/** A limit as the field shows it: no limit is an empty field. */
export const limitText = (limit: number | null | undefined): string => (limit == null ? "" : String(limit));

/** What was typed as a limit: `null` for no limit, `undefined` when it is not a whole number from 0. A number that
 * JavaScript cannot hold exactly is refused too, as another one would be sent. */
export function parseLimit(text: string): number | null | undefined {
  const t = text.trim();
  if (t === "") return null;
  const n = /^\d+$/.test(t) ? Number(t) : NaN;
  return Number.isSafeInteger(n) ? n : undefined;
}
