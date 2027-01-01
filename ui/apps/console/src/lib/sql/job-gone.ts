// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A query's own job answered 404 or 403: what was read of its workspace's jobs may not be theirs to read any more.
import type { Query, QueryClient } from "@tanstack/svelte-query";
import { workspaceIds } from "#lib/api/client.ts";
import { forgetAll } from "#lib/jobs/unlist.ts";
import { resetEach } from "#lib/queries/reset.ts";

/** Forgets what was read of the jobs of workspace `id`, under each address the pages had for it: its name, one it had
 *  before, or its id. A person who was taken out of the workspace gets the same 404 for each of its jobs; what is still
 *  theirs is read anew. `done`: the address for which it was forgotten already. To be called once the refused read
 *  (`refused`, its key) has ended, as `orGone` does: it would else be sent anew for good. */
export function forgetJobsOf(
  client: QueryClient,
  id: string | undefined,
  refused: readonly unknown[],
  done: string | undefined,
): void {
  const at = (q: Query) => q.queryKey[1] as string;
  const reads = () =>
    client.getQueryCache().findAll({ predicate: ({ queryKey: [w, , run] }) => w === "w" && run === "run" });
  // Whose a name was when it was read is what counts, and the requests went by the list the console had. One that the
  // list does not have may have been this workspace's.
  const others = (q: Query) => {
    const is = workspaceIds.held(at(q));
    return is !== undefined && is.id !== id;
  };
  for (const ws of new Set(
    reads()
      .filter((q) => !others(q))
      .map(at),
  ))
    if (ws !== done) forgetAll(client, ws, true, refused);
  // The name is another workspace's by now, whose page keeps what was typed in it. What was read before that, or is on
  // its way for the first time, may be this one's.
  const rest = reads().filter(others);
  for (const q of rest)
    if (!q.isActive() && q.state.fetchStatus === "idle") client.removeQueries({ queryKey: q.queryKey, exact: true });
  const before = ({ state }: Query, since: number) =>
    state.data === undefined ? state.fetchStatus !== "idle" : state.data !== null && state.dataUpdatedAt < since;
  const old = new Set(rest.filter((q) => before(q, workspaceIds.held(at(q))?.since ?? 0)));
  // An answer that came since may have been asked for before: the page shows it while it is read again.
  const shown = new Set(rest.filter((q) => !old.has(q) && q.isActive() && q.state.data != null));
  resetEach(client, { predicate: (q) => old.has(q) });
  void client.invalidateQueries({ predicate: (q) => shown.has(q) });
}
