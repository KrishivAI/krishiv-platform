// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// When a workspace is "not found" and when a 404 only means the server does not serve that read yet. The workspace
// list (`/org/workspaces`, 200) decides absence; a 404 from any other read inside a listed workspace is "coming in a
// later release", never "Not found" (X8 still holds: an unlisted workspace is hidden).
import { ApiError } from "#lib/api/client.ts";

/** A read the server answered 404. */
export function isNotServed(error: unknown): boolean {
  return error instanceof ApiError && error.status === 404;
}

/** Whether an address's `ws`, a name or an id, is in the list. */
export function isListed(items: readonly { readonly id: string; readonly name: string }[], ws: string): boolean {
  return items.some((w) => w.name === ws || w.id === ws);
}

/**
 * The workspace is hidden from the person only when the capability read answered 404, the workspace list was read,
 * the list has no next page, and the workspace is not in it. A listed workspace always renders; before the list
 * is read nothing is decided.
 */
export function workspaceHidden(
  capsError: unknown,
  list:
    | {
        readonly items: readonly { readonly id: string; readonly name: string }[];
        readonly next_page_token?: string | null;
      }
    | undefined,
  ws: string,
): boolean {
  // A list with a next page does not name every workspace: absence is not decided then (TODO(UI-F)).
  if (list === undefined || list.next_page_token) return false;
  return isNotServed(capsError) && !isListed(list.items, ws);
}
