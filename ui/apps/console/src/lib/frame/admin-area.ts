// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The menu of the settings, in the left section of their pages. With one workspace there is one area: the workspace's
// pages and the installation's in one menu, whichever address a page has. With several, each workspace has an area of
// its own, and the organization's is `/org`. Apart from `menu.ts`, so a workspace page does not load it (U5's 90 KB).
import { ORG_MENU, orgLabel, orgMenu } from "./admin.ts";
import { menuLabel } from "./labels.ts";
import { general } from "#lib/i18n/gen/admin.ts";
import { groupOperate, groupPeople, menuSettings } from "#lib/i18n/gen/frame.ts";
import { consolePath } from "#lib/nav.ts";
import { type Group, type MenuEntry, shownMenu, workspaceBase } from "./menu.ts";

const ORDER: readonly (readonly [Group, readonly string[]])[] = [
  ["people", ["overview", "access", "people", "teams", "service-principals", "agents", "sign-in"]],
  ["operate", ["computes", "usage", "quotas", "audit", "system"]],
  ["manage", ["settings", "workspaces", "flags"]],
];

/** The icons of the workspace's own pages. */
const ICONS: Readonly<Record<string, MenuEntry["icon"]>> = {
  access: "users",
  computes: "cpu",
  usage: "usage",
  audit: "audit",
};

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
 * The entries of a workspace's settings. A page both sides have (Audit, Settings) is one entry: it opens the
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
            icon: there?.icon ?? ICONS[id] ?? "sliders",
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

/** The organization's own pages in the same groups, where it is apart from its workspaces. */
const orgEntries = (several: boolean | undefined): readonly MenuEntry[] =>
  ORDER.flatMap(([group, ids]) =>
    ids.flatMap((id) =>
      orgMenu(several)
        .filter((e) => e.id === id)
        .map((e) => ({ ...e, group, root: "/org" })),
    ),
  );

export interface AdminPage extends Omit<AdminOf, "ws"> {
  /** The workspace whose settings these are; `undefined` on an `/org` page of an organization with several. */
  readonly ws: string | undefined;
}

/** The menu of the settings, on a page of a workspace or of the organization. */
export const adminEntries = ({ ws, ...at }: AdminPage): readonly MenuEntry[] => {
  if (ws !== undefined) return adminMenu({ ws, ...at });
  // Also a person without any workspace, who may open none of the organization's pages.
  return at.org ? orgEntries(at.several) : [];
};

/** The name of an entry of `adminMenu`. "Settings" is the name of them all, so its first page is "General" here. */
export const adminLabel = (id: string): string => {
  if (id === "settings") return general();
  return ORG_MENU.some((e) => e.id === id) ? orgLabel(id) : menuLabel(id);
};

const GROUP: Record<Group, () => string> = { people: groupPeople, operate: groupOperate, manage: menuSettings };
/** The heading of a group of `adminMenu`. */
export const groupName = (group: Group | undefined): string | undefined => group && GROUP[group]();

/** The entry of the settings' menu that an address of the console is under. The organization's own entries name no root. */
export function adminCurrent(entries: readonly MenuEntry[], pathname: string): string | undefined {
  const under = (path: string) => pathname === consolePath(path) || pathname.startsWith(`${consolePath(path)}/`);
  return entries.find((e) => {
    const pages = [e.path, ...(e.pages ?? []).map((p) => p.path), ...(e.under ?? [])];
    // The organization's Overview is the root itself: only that address, not the pages under it.
    if (e.path === "") return pathname === consolePath(e.root ?? "/org");
    return [...pages.map((p) => (e.root ?? "/org") + p), ...(e.also ?? [])].some(under);
  })?.id;
}
