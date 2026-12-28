// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The menu of the Admin area. With one workspace there is one area: the workspace's pages and the installation's in one
// menu, whichever address a page has. With several, each workspace has an area of its own, and the organization's is
// `/org`. Apart from `menu.ts`, so a workspace page does not load it (U5's 90 KB).
import { ORG_MENU, orgLabel, orgMenu } from "./admin.ts";
import { menuLabel } from "./labels.ts";
import { type Group, type MenuEntry, shownMenu, workspaceBase } from "./menu.ts";

export { default as AdminHead } from "./AdminHead.svelte";

const ORDER: readonly (readonly [Group, readonly string[]])[] = [
  ["people", ["access", "people", "teams", "service-principals", "agents", "sign-in"]],
  ["operate", ["usage", "quotas", "audit", "system"]],
  ["manage", ["settings", "flags"]],
];

export interface AdminOf {
  readonly ws: string;
  /** The pages the server names for this person in the workspace; `undefined` where it does not say. */
  readonly ids: readonly string[] | undefined;
  /** Whether the person administers the organization. */
  readonly org: boolean;
  /** `severalWorkspaces()`. */
  readonly several: boolean | undefined;
}

/**
 * The entries of a workspace's Admin area. A page both sides have (Audit, Settings) is one entry: it opens the
 * workspace's side where the person may see it, and is current on either.
 */
export function adminMenu({ ws, ids, org, several }: AdminOf): readonly MenuEntry[] {
  const base = workspaceBase(ws);
  const own = shownMenu(ids).find((e) => e.id === "admin")?.pages ?? [];
  const installation = org && several === false ? orgMenu(several) : [];
  return ORDER.flatMap(([group, ids]) =>
    ids.flatMap((id): MenuEntry[] => {
      const here = own.find((p) => p.id === id);
      const there = installation.find((e) => e.id === id);
      if (here)
        return [
          {
            id,
            icon: here.icon ?? "shield",
            path: here.path,
            group,
            root: base,
            ...(there && { also: [`/org${there.path}`] }),
          },
        ];
      return there ? [{ ...there, group, root: "/org" }] : [];
    }),
  );
}

/** The name of an entry of `adminMenu`. */
export const adminLabel = (id: string): string => (ORG_MENU.some((e) => e.id === id) ? orgLabel(id) : menuLabel(id));
