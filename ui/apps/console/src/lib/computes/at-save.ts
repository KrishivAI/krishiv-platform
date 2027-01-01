// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What a form that saves something on a compute reads at the click.
import type { QueryClient } from "@tanstack/svelte-query";
import { workspaceIds } from "#lib/api/client.ts";
import { toChoose } from "./choose.ts";
import { allComputes, usableComputesQuery } from "./queries.ts";

/**
 * The computes to use for a save, always read anew: one deleted a moment ago is not saved. A failed read fails the
 * save. `ws` is the id of the workspace called `name` when the draft was begun.
 */
export async function usableComputesNow(client: QueryClient, name: string, ws: string) {
  const items = (await allComputes(ws, true)).items.filter(toChoose);
  // What the page and its forms show is older than this, also the answer of a read still on its way: dropped, and read again.
  const { queryKey } = usableComputesQuery(name);
  await client.cancelQueries({ queryKey });
  void client.invalidateQueries({ queryKey });
  return items;
}

/**
 * The workspace's part of the address after a save: its name, or its id when the name is another workspace's by now or
 * the names cannot be read. The console opens both. The names are read anew: those held may be from before the save.
 */
export async function addressOf(name: string, id: string): Promise<string> {
  if (name === id) return id;
  workspaceIds.forget();
  return (await workspaceIds.idOf(name).catch(() => undefined)) === id ? name : id;
}
