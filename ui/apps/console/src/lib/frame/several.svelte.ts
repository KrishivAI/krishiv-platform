// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Whether the console speaks of workspaces at all. An installation with one workspace shows neither its name nor the
// page that manages workspaces; every page asks here, so they agree. The frame reads the list and fills the state.

/** The part of the workspace list (`/org/workspaces`) the decision needs. */
export interface WorkspaceList {
  readonly items: readonly { readonly name: string }[];
  readonly next_page_token?: string | null;
}

/** What is known of the list: its read, and whether that read failed. */
export interface WorkspaceRead {
  readonly data?: WorkspaceList | undefined;
  readonly isError?: boolean;
}

/**
 * Whether workspaces are named and managed. Hidden only when the list was read, has no next page and holds exactly one;
 * `undefined` until it is read. A read that failed hides nothing.
 *
 * `edition` is the one place where a server's word on its edition plugs in: an edition made for several workspaces
 * passes `true` and shows them even while there is one. No server sends it yet.
 */
export function workspacesShown(read: WorkspaceRead, edition?: boolean): boolean | undefined {
  if (edition) return true;
  if (read.data) return Boolean(read.data.next_page_token) || read.data.items.length !== 1;
  return read.isError ? true : undefined;
}

let held = $state<boolean | undefined>();
let only = $state<string | undefined>();

/** The frame's: keeps the last answer while a list is read again. */
export function setWorkspaceRead(read: WorkspaceRead): void {
  held = workspacesShown(read) ?? held;
  only = held === false ? (read.data?.items[0]?.name ?? only) : undefined;
}

/** `true`: name workspaces; `false`: there is one, name none; `undefined`: not known yet, name none. */
export const severalWorkspaces = (): boolean | undefined => held;

/** Whether `name` is that of the one workspace there is, which a list of past events leaves out. */
export const isOnlyWorkspace = (name: string | null | undefined): boolean => only !== undefined && name === only;

/** The workspace's part of a page title, `acme · `, or nothing where workspaces are not named. */
export const inWorkspace = (ws: string | undefined): string => (held && ws ? `${ws} · ` : "");
