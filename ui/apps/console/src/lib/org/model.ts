// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization itself and its workspaces, for the Admin area: the reads, the names the server takes and what the
// pages say when it refuses one.
import { api, ApiError, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as s from "#lib/i18n/gen/orgsettings.ts";
import * as m from "#lib/i18n/gen/workspaces.ts";
import { keys } from "#lib/query.ts";

export type Workspace = components["schemas"]["Workspace"];

/** The organization's events that change a workspace. */
export const WORKSPACE_EVENTS = [
  "workspace.created",
  "workspace.create_failed",
  "workspace.deleted",
  "workspace.renamed",
  "workspace.restored",
] as const;

// `workspace` is the subject type of `workspace.*`, so the organization's stream refreshes both reads. The
// console's own list (`keys.workspaces()`) is another key: a rename here refreshes it itself.
/** Every workspace read of the Admin area. */
export const workspaceAll = () => [...keys.org(), "workspace"] as const;

/** Every workspace of the organization, every page. */
export const workspacesQuery = () => ({
  queryKey: [...workspaceAll(), "list"] as const,
  queryFn: async () => {
    const items: Workspace[] = [];
    let next: string | undefined;
    do {
      const got = body(
        await api.GET("/api/v1/org/workspaces", {
          params: { query: { page_size: "1000", ...(next === undefined ? {} : { page_token: next }) } },
        }),
      );
      items.push(...got.items);
      next = got.next_page_token ?? undefined;
    } while (next !== undefined);
    return items;
  },
});

/** One workspace, with the `version` a rename is based on. */
export const workspaceQuery = (id: string) => ({
  queryKey: [...workspaceAll(), "one", id] as const,
  queryFn: async () => body(await api.GET("/api/v1/org/workspaces/{ws}", { params: { path: { ws: id } } })),
});

export function stateWord(state: Workspace["state"]): string {
  switch (state) {
    case "creating":
      return m.stateCreating();
    case "active":
      return m.stateActive();
    case "deleted":
      return m.stateDeleted();
    default:
      return state; // a state this console does not know yet
  }
}

/** The badge's colour class; a state this console does not know has none. */
export function stateTone(state: Workspace["state"]): string {
  switch (state) {
    case "creating":
      return "k-badge--info";
    case "active":
      return "k-badge--ok";
    case "deleted":
      return "k-badge--warn";
    default:
      return "";
  }
}

/** Why a workspace name cannot be sent; `undefined` when it can. The server also refuses its reserved names. */
export function workspaceNameProblem(name: string): string | undefined {
  const n = name.trim();
  if (n === "") return m.nameRequired();
  return /^[A-Za-z][A-Za-z0-9_-]{0,62}$/.test(n) ? undefined : m.nameInvalid();
}

/** What the page says when the server refuses a name: a `409` is another workspace with it, a `400` says itself what
 * is wrong with it; `undefined` for any other error. */
export function workspaceNameRefusal(error: unknown, name: string): string | undefined {
  if (!(error instanceof ApiError)) return undefined;
  if (error.status === 409) return m.nameTaken({ name });
  return error.status === 400 ? error.message : undefined;
}

/** Why an organization name cannot be sent; `undefined` when it can. Control and format characters are refused here
 * because nobody sees them in the field. */
export function organizationNameProblem(name: string): string | undefined {
  const n = name.trim();
  if (n === "") return s.nameRequired();
  if ([...n].length > 100) return s.nameLong();
  return /[\p{Cc}\p{Cf}]/u.test(n) ? s.nameHidden() : undefined;
}
