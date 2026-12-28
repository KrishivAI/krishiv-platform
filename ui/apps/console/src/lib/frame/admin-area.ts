// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The menu of the Admin area. With one workspace there is one area: the workspace's pages and the installation's in one
// menu, whichever address a page has. With several, each workspace has an area of its own, and the organization's is
// `/org`. Apart from `menu.ts`, so a workspace page does not load it (U5's 90 KB).
import { ORG_MENU, orgLabel, orgMenu } from "./admin.ts";
import { menuLabel } from "./labels.ts";
import { consolePath } from "#lib/nav.ts";
import { ACCESS_REQUESTS_SERVED } from "#lib/requests/served.ts";
import { type Group, type MenuEntry, shownMenu, workspaceBase } from "./menu.ts";

export { default as AdminHead } from "./AdminHead.svelte";

const ORDER: readonly (readonly [Group, readonly string[]])[] = [
  ["people", ["overview", "access", "people", "teams", "service-principals", "agents", "sign-in"]],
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

export interface AdminPage extends Omit<AdminOf, "ws"> {
  /** The workspace whose page is open; `undefined` on an `/org` page. */
  readonly ws: string | undefined;
  /** The only workspace there is, where there is one. */
  readonly only: string | undefined;
  /** The route of the open page, and its address's query. */
  readonly route: string;
  readonly search: string;
}

/**
 * The menu that an Admin page is shown with. `undefined` on a workspace page that keeps the workspace's own menu: the
 * person has no Admin entry, the number of workspaces is not known yet, or the page is the inbox of access requests,
 * which people who manage one object answer too.
 */
export function adminEntries(at: AdminPage): readonly MenuEntry[] | undefined {
  const { ws, only, ids, org, several } = at;
  if (ws === undefined) return only === undefined ? orgMenu(several) : adminMenu({ ws: only, ids, org, several });
  const inbox =
    ACCESS_REQUESTS_SERVED &&
    at.route === "/(app)/w/[ws]/access" &&
    new URLSearchParams(at.search).get("tab") === "requests";
  if (inbox || several === undefined || !shownMenu(ids).some((e) => e.id === "admin")) return undefined;
  return adminMenu({ ws, ids, org, several });
}

/** The name of an entry of `adminMenu`. */
export const adminLabel = (id: string): string => (ORG_MENU.some((e) => e.id === id) ? orgLabel(id) : menuLabel(id));

/** The entry of an Admin menu that an address of the console is under. The organization's own entries name no root. */
export function adminCurrent(entries: readonly MenuEntry[], pathname: string): string | undefined {
  const under = (path: string) => pathname === consolePath(path) || pathname.startsWith(`${consolePath(path)}/`);
  return entries.find((e) => {
    const pages = [e.path, ...(e.pages ?? []).map((p) => p.path), ...(e.under ?? [])];
    // The organization's Overview is the root itself: only that address, not the pages under it.
    if (e.path === "") return pathname === consolePath(e.root ?? "/org");
    return [...pages.map((p) => (e.root ?? "/org") + p), ...(e.also ?? [])].some(under);
  })?.id;
}
