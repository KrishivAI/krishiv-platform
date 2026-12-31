// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The workspace a form saves in that puts something on a compute. What it reads at the click is in `at-save.ts`. Both are
// apart from the pages' own reads, so that a page without such a form does not load them.
import { ApiError, workspaceIds } from "#lib/api/client.ts";
import { isWorkspaceId } from "#lib/api/workspace-ids.ts";
import { nameGone } from "#lib/i18n/gen/saving.ts";
import type { IdIn } from "./queries.ts";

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
