// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A query's own job answered 404 or 403: what was read of its workspace's jobs may not be theirs to read any more.
import type { QueryClient } from "@tanstack/svelte-query";
import { workspaceIds } from "#lib/api/client.ts";
import { isWorkspaceId } from "#lib/api/workspace-ids.ts";
import { forgetAll } from "#lib/jobs/unlist.ts";

/** Forgets what was read of the jobs of workspace `id`, under each address the pages had for it: its name, one it had
 *  before, or its id. A person who was taken out of the workspace gets the same 404 for each of its jobs; what is still
 *  theirs is read anew. `done`: the address for which it was forgotten already. */
export async function forgetJobsOf(
  client: QueryClient,
  id: string | undefined,
  refused: readonly unknown[],
  done: string | undefined,
): Promise<void> {
  const reads = () =>
    client.getQueryCache().findAll({ predicate: ({ queryKey: [w, , run] }) => w === "w" && run === "run" });
  const all = new Set(reads().map((q) => q.queryKey[1] as string));
  const whose = new Map(
    await Promise.all([...all].map(async (at) => [at, await workspaceIds.idOf(at).catch(() => undefined)] as const)),
  );
  // A name that is nobody's now, or cannot be looked up, may have been this workspace's. One that is another's by now
  // is that one's page, which keeps what was typed in it.
  const others = (at: string) => {
    const is = whose.get(at);
    return is !== undefined && isWorkspaceId(is) && is !== id;
  };
  // Once the refused read has ended, as `orGone` does.
  setTimeout(() => {
    for (const at of all) if (at !== done && !others(at)) forgetAll(client, at, true, refused);
    // What no page shows may be from when the name was this workspace's.
    for (const q of reads())
      if (!q.isActive() && q.state.fetchStatus === "idle" && others(q.queryKey[1] as string))
        client.removeQueries({ queryKey: q.queryKey, exact: true });
  });
}
