// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

/** The last time any of them signed it in. */
export function lastUsedAt(ways: readonly { last_used_at?: string | null }[]): string | undefined {
  let last: string | undefined;
  for (const { last_used_at: at } of ways) if (at && (!last || Date.parse(at) > Date.parse(last))) last = at;
  return last;
}
