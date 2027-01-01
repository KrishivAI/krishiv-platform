// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A `403` to a read of jobs or runs: the person may not read the workspace any more, so nothing read before stays.
import type { Query, QueryClient } from "@tanstack/svelte-query";
import { ApiError } from "#lib/api/client.ts";

/** What a list's read is given. */
export type PageOf = { client: QueryClient; queryKey: readonly unknown[]; pageParam: string | undefined };

/** Forgets what was read of the workspace's jobs and runs. What a page still shows of it is asked for again, but only
 *  the first time (`first`): a page that shows what may still be read would else ask without end. */
export function forgetAll(client: QueryClient, ws: string, first: boolean): void {
  const read = { queryKey: ["w", ws, "run"], predicate: (q: Query) => q.state.data != null };
  if (first) void client.resetQueries(read);
  else client.removeQueries({ ...read, type: "inactive" });
}

/** A list's read. The first refusal is that of a list that had an answer before. */
export async function orRefused<T>(of: Omit<PageOf, "pageParam">, ws: string, read: () => Promise<T>): Promise<T> {
  try {
    return await read();
  } catch (error) {
    if (error instanceof ApiError && error.status === 403)
      forgetAll(of.client, ws, of.client.getQueryData(of.queryKey) !== undefined);
    throw error;
  }
}
