// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Forgetting several reads that one page shows together.
import type { Query, QueryClient, QueryFilters } from "@tanstack/svelte-query";
import { flushSync } from "svelte";

/** `resetQueries`, one read after the other, with the page brought up to date after each. All at once, a part of a page
 *  is told that its read was forgotten after the thing it was given to show is gone and before the part is taken off the
 *  page: it then asks for the read of nothing and throws, and the whole page is lost. Not to be called from an effect.
 *  `then` is called with each after it was forgotten and before it is read again. */
export function resetEach(client: QueryClient, filters: QueryFilters, then?: (read: Query) => void): void {
  const due = new Set(client.getQueryCache().findAll(filters));
  for (const read of due) {
    read.reset();
    then?.(read);
    flushSync();
  }
  void client.refetchQueries({ type: "active", predicate: (q) => due.has(q) });
}
