// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Whether the console speaks of workspaces at all. An installation with one workspace shows neither its name nor the
// page that manages workspaces; every page asks here, so they agree. The frame reads the list and fills the state.

/** What is asked of one workspace. */
export interface WorkspaceEntry {
  readonly id?: string | null;
  readonly name?: string | null;
  readonly state?: string;
}

/** The part of the workspace list (`/org/workspaces`) the decision needs. */
export interface WorkspaceList {
  readonly items: readonly WorkspaceEntry[];
  readonly next_page_token?: string | null;
}

/** What is known of the list: its read, and whether that read failed. */
export interface WorkspaceRead {
  readonly data?: WorkspaceList | undefined;
  readonly isError?: boolean;
}

/**
 * Whether workspaces are named and managed. Hidden only when the list was read, has no next page and holds exactly one
 * that is not deleted: with only a deleted one an administrator needs the page to make another. `undefined` until the
 * list is read. A read that failed hides nothing.
 *
 * `edition` is the one place where a server's word on its edition plugs in: an edition made for several workspaces
 * passes `true` and shows them even while there is one. No server sends it yet.
 */
export function workspacesShown(read: WorkspaceRead, edition?: boolean): boolean | undefined {
  if (edition) return true;
  if (read.data) {
    const { items, next_page_token } = read.data;
    return Boolean(next_page_token) || items.length !== 1 || items[0]?.state === "deleted";
  }
  return read.isError ? true : undefined;
}

let held = $state<boolean | undefined>();
let only = $state.raw<WorkspaceEntry | undefined>();

/**
 * The frame's. A list that is read again keeps its data meanwhile, so nothing is kept here: after a sign-out, which
 * empties the reads, the next person's frame starts from "not known".
 */
export function setWorkspaceRead(read: WorkspaceRead): void {
  held = workspacesShown(read);
  only = held === false ? read.data?.items[0] : undefined;
}

/** `true`: name workspaces; `false`: there is one, name none; `undefined`: not known yet, name none. */
export const severalWorkspaces = (): boolean | undefined => held;

/**
 * Whether a list of past events names this workspace. Not the one there is, known by its id also under an earlier name;
 * and none before the list is read.
 */
export const namesWorkspace = (w: WorkspaceEntry): boolean =>
  held === true || (only !== undefined && w.id !== only.id && w.name !== only.name);

/** The workspace's part of a page title, `acme · `, or nothing where workspaces are not named. */
export const inWorkspace = (ws: string | undefined): string => (held && ws ? `${ws} · ` : "");
