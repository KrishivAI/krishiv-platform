// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What a form that saves something on a compute reads at the click. Apart from the pages' own reads, so that a page
// without such a form does not load it.
import type { QueryClient } from "@tanstack/svelte-query";
import { ApiError, workspaceIds } from "#lib/api/client.ts";
import { isWorkspaceId } from "#lib/api/workspace-ids.ts";
import { nameGone } from "#lib/i18n/gen/saving.ts";
import { toChoose } from "./only.ts";
import { allComputes, usableComputesQuery } from "./queries.ts";

/**
 * The id of the workspace a save goes to. A name that no workspace has now fails the save: as a name it would be looked
 * up again for each request, and by then it may be another workspace's.
 */
export async function savingIn(name: string): Promise<string> {
  const ws = await workspaceIds.idOf(name);
  if (!isWorkspaceId(ws)) {
    // The console's own refusal, in the shape of the server's: there is no support id to show.
    throw new ApiError(404, { code: "not_found", class: "not_found", message: nameGone(), support_id: "" });
  }
  return ws;
}

/**
 * The same list for a save, always read anew: a compute deleted a moment ago is not saved. A failed read fails the save.
 * `ws` is the workspace's id, for the request that saves: by then its name may be another workspace's.
 */
export async function usableComputesNow(client: QueryClient, name: string) {
  const ws = await savingIn(name);
  const items = (await allComputes(ws, true)).items.filter(toChoose);
  // What the page shows is older than this, also the answer of a read still on its way: dropped, and read again.
  const { queryKey } = usableComputesQuery(name);
  await client.cancelQueries({ queryKey });
  void client.invalidateQueries({ queryKey });
  return { ws, items };
}

/**
 * The workspace's part of the address after a save: its name, or its id when the name is another workspace's by now or
 * the names cannot be read. The console opens both.
 */
export const addressOf = async (name: string, id: string): Promise<string> =>
  (await workspaceIds.idOf(name).catch(() => undefined)) === id ? name : id;
