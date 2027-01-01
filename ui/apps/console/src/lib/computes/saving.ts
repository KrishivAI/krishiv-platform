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

/** Which workspace has the name could not be learnt. */
export class NotKnown extends Error {}

/**
 * The same for a window that is opened from a page: asked once, as it opens. When that fails nothing is saved from the
 * window, as a later look-up may find the workspace that got the name meanwhile. A session that ended or asks for its
 * second factor stays the server's own answer, which leads to sign-in.
 */
export function pinnedTo(name: string): IdIn {
  const id = savingIn(name).catch((e: unknown) => {
    throw e instanceof ApiError && [401, 403, 404].includes(e.status) ? e : new NotKnown("", { cause: e });
  });
  void id.catch(() => undefined);
  return Object.assign(() => id, { draft: ++drafts });
}

/**
 * One for each draft: the id of the workspace it is saved in, looked up once and then kept. A form asks as it opens, so
 * that every try to save goes to the workspace the draft was written in, whichever one has the name by then.
 */
export function savingTo(): IdIn {
  const ids = new Map<string, string>();
  const idIn = async (name: string) => {
    const found = ids.get(name) ?? (await savingIn(name));
    // Of two lookups at once the first answer stays.
    const id = ids.get(name) ?? found;
    ids.set(name, id);
    return id;
  };
  return Object.assign(idIn, { draft: ++drafts });
}
