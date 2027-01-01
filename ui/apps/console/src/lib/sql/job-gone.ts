// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A query's own job answered 404 or 403: what was read of its workspace's jobs may not be theirs to read any more.
import type { QueryClient } from "@tanstack/svelte-query";
import { workspaceIds } from "#lib/api/client.ts";
import { forgetAll } from "#lib/jobs/unlist.ts";

/** Forgets what was read of the jobs of workspace `id`, under each address the pages had for it: its id, its name, and
 *  one it had before. A name that is another workspace's by now is read anew too: an answer kept under it may be from
 *  before, and its own time does not say whom it was asked of. What was never this workspace's stays as it is.
 *  A person who was taken out of the workspace gets the same 404 for each of its jobs; what is still theirs is read
 *  anew. `id` is undefined when it could not be learnt: then it may be any. `done`: the address for which it was
 *  forgotten already. To be called once the refused read (`refused`, its key) has ended, as `orGone` does: it would else
 *  be sent anew for good. */
export function forgetJobsOf(
  client: QueryClient,
  id: string | undefined,
  refused: readonly unknown[],
  done: string | undefined,
): void {
  const reads = client.getQueryCache().findAll({ predicate: ({ queryKey: [w, , run] }) => w === "w" && run === "run" });
  for (const ws of new Set(reads.map((q) => q.queryKey[1] as string)))
    if (ws !== done && (id === undefined || workspaceIds.stoodFor(ws, id))) forgetAll(client, ws, true, refused);
}
