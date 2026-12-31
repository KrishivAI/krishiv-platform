// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What a form that saves something on a compute reads at the click. Apart from the pages' own reads, so that a page
// without such a form does not load it.
import type { QueryClient } from "@tanstack/svelte-query";
import { ApiError, workspaceIds } from "#lib/api/client.ts";
import { isWorkspaceId } from "#lib/api/workspace-ids.ts";
import { nameGone } from "#lib/i18n/gen/saving.ts";
import { toChoose } from "./only.ts";
import { allComputes, usableComputesQuery, type IdIn } from "./queries.ts";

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

let drafts = 0;

/**
 * One for each draft: the id of the workspace it is saved in, looked up once and then kept. A form asks as it opens, so
 * that every try to save goes to the workspace the draft was written in, whichever one has the name by then.
 */
export function savingTo(): IdIn {
  const ids = new Map<string, string>();
  const idIn = async (name: string) => {
    const held = ids.get(name);
    if (held !== undefined) return held;
    const found = await savingIn(name);
    // Of two lookups at once the first answer stays.
    const id = ids.get(name) ?? found;
    ids.set(name, id);
    return id;
  };
  return Object.assign(idIn, { draft: ++drafts });
}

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
