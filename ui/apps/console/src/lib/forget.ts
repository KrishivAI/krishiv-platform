// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What was read before the server refused it. A failed read keeps the data of the one before, so a refusal must take
// that data along: the next read may fail in another way, which says nothing of who may see it.
import type { QueryClient, QueryKey } from "@tanstack/svelte-query";

/** Drops what the read `key` holds. Its error stays, so a page still says that the thing is gone. */
export function forget(client: QueryClient, key: QueryKey): void {
  const query = client.getQueryCache().find({ queryKey: key, exact: true });
  if (query?.state.data !== undefined) query.setState({ data: undefined, dataUpdatedAt: 0 });
}
