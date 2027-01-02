// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the answer to an action on a job or run does to what was read of it.
import type { QueryClient } from "@tanstack/svelte-query";

/** The answer to an action on a job or run, put over what was read of it. Only there: a read may have said that it is
 *  gone (`orGone` in `one.ts`), another one may have its name by now, and what is not read yet is read. It is no read: what was due
 *  to be read again stays due, and a read on its way, which may be from before the action, is sent anew. */
export async function keepAnswer<T extends { id: string }>(client: QueryClient, key: readonly unknown[], done: T) {
  const reading = client.getQueryState(key)?.fetchStatus !== "idle";
  await client.cancelQueries({ queryKey: key, exact: true });
  client.setQueryData(key, (now: T | null | undefined) => (now?.id === done.id ? done : undefined), {
    updatedAt: client.getQueryState(key)?.dataUpdatedAt,
  });
  if (reading) await client.invalidateQueries({ queryKey: key, exact: true });
}
