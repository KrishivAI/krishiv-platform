// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The menus of the frame: the workspace menu in its groups' order, each entry shown only when the capability report
// names it (hidden means absent, X8), paths under `/w/{ws}`; its "Admin" entry leads to the Admin area, whose menu is in
// `admin-area.ts`. The pages of the organization, paths under `/org`, have their entries in `admin.ts`.
import { TABLE_LOADS_SERVED } from "#lib/catalog/served.ts";
import { frameKeys as keys } from "#lib/frame-query.ts";
import { ACCESS_REQUESTS_SERVED } from "#lib/requests/served.ts";
import type { IconName } from "#lib/ui/icons.ts";

/** A palette command. */
export type Command = { id: string; label: string; /** Said beside the label. */ kind?: string; run: () => void };

/**
 * Where a frame is: one workspace, the Admin area of the organization (`/org`) or the person's own pages (`/me`). A
 * workspace's own Admin pages bring that area's menu with them.
 */
export type Area =
  | { kind: "workspace"; ws: string; menu?: readonly MenuEntry[]; label?: (id: string) => string }
  | { kind: "org"; menu: readonly MenuEntry[]; label: (id: string) => string }
  | { kind: "me" };

/** The menu's groups; `home`, `work` and `admin` have no heading. */
export type Group = "home" | "explore" | "build" | "operate" | "manage" | "people" | "work" | "admin";

/** A page of an entry that has several (its tabs); `id` is the capability report's. `icon`: its own in the palette. */
export type MenuPage = { id: string; path: string; icon?: IconName };

/**
 * `pages`: the tabs of an entry that has several; `under`: other addresses the entry stands for. `root`: what `path` is
 * under when that is not the area's own (the Admin area holds pages of the workspace and of the organization); `also`:
 * other pages the entry stands for, each with its whole path.
 */
export type MenuEntry = {
  id: string;
  icon: IconName;
  path: string;
  group: Group;
  pages?: readonly MenuPage[];
  under?: readonly string[];
  root?: string;
  also?: readonly string[];
};

export const WORKSPACE_MENU: readonly MenuEntry[] = [
  { id: "home", icon: "home", path: "", group: "home" },
  { id: "catalog", icon: "db", path: "/catalog", group: "explore" },
  { id: "sql", icon: "code", path: "/sql", group: "explore" },
  { id: "dashboards", icon: "dash", path: "/dashboards", group: "explore" },
  { id: "files", icon: "folder", path: "/files", group: "explore" },
  { id: "jobs", icon: "jobs", path: "/jobs", group: "build", under: ["/projects"] },
  { id: "pipelines", icon: "pipe", path: "/pipelines", group: "build" },
  {
    id: "activity",
    icon: "pulse",
    path: "/queries",
    group: "operate",
    pages: [
      { id: "queries", path: "/queries" },
      { id: "alerts", path: "/alerts" },
      { id: "monitoring", path: "/monitoring" },
    ],
  },
  { id: "computes", icon: "cpu", path: "/computes", group: "operate" },
  // Before Admin, whose pages share the address `/access`: what waits for a person's answer is not an Admin page.
  {
    id: "requests",
    icon: "bell",
    path: "/access?tab=requests",
    group: "manage",
    pages: [
      { id: "requests", path: "/access?tab=requests" },
      { id: "approvals", path: "/approvals" },
    ],
  },
  {
    id: "admin",
    icon: "shield",
    path: "/access",
    group: "manage",
    pages: [
      { id: "access", path: "/access", icon: "shield" },
      { id: "usage", path: "/usage", icon: "usage" },
      { id: "audit", path: "/audit", icon: "audit" },
      { id: "settings", path: "/settings", icon: "sliders" },
    ],
  },
];

/**
 * The workspace pages this console build has (a route under `routes/(app)/w/[ws]`). The capability report may name
 * an area whose page ships in a later release: its entry
 * stays hidden, as a menu entry that leads to "Not found" would. Add an id here with its page.
 *
 * "jobs" has its pages but not its entry: the engine this release pins (`engine-version.toml`) cannot run a job's SQL
 * task. Row CN-E1, which moves the pin, puts "jobs" back here and "job" back in `NEW_PAGES`.
 *
 * "pipelines" has its pages but not its entry for the same reason: that engine cannot check or deploy a pipeline. The
 * move of the pin adds "pipelines" here and "pipeline" to `NEW_PAGES`, with the server's `capability_lists.rs`.
 *
 * "files" has its page but not its entry: no server route makes a volume yet, so the page would always be empty. Add it
 * here, and in the server's `capability_lists.rs`, when one does.
 */
export const WORKSPACE_PAGES: ReadonlySet<string> = new Set([
  "home",
  "catalog",
  "sql",
  "dashboards",
  "alerts",
  "computes",
  "queries",
  "monitoring",
  "access",
  "approvals",
  "audit",
  "usage",
  "settings",
]);

/**
 * The "+ New" kinds whose page this console build has (see `WORKSPACE_PAGES`). "table" (Load data) has its
 * entry when the server loads a file into a table.
 */
export const NEW_PAGES: ReadonlySet<string> = new Set([
  "query",
  "dashboard",
  "catalog",
  "connection",
  "alert",
  "compute",
  ...(TABLE_LOADS_SERVED ? ["table"] : []),
]);

/** The kinds of "+ New" a person may make here: what the capability report allows and this build has a page for. */
export function newKinds(create: readonly string[] | undefined): string[] {
  return (create ?? []).filter((kind) => NEW_PAGES.has(kind));
}

/**
 * The entries of a workspace's menu for the pages the capability report names; without a report every entry, and with
 * one that names nothing (not read yet) none. Everybody gets the access requests: whoever manages one object answers
 * its requests, and whoever asked reads the answer there. `org`: the person administers the organization, whose pages
 * are in this workspace's Admin area; the entry then leads there also without a workspace page of that area.
 */
export function shownMenu(
  ids: readonly string[] | undefined,
  requests: boolean = ACCESS_REQUESTS_SERVED,
  org = false,
): MenuEntry[] {
  if (ids?.length === 0) return [];
  const may = (id: string) => (id === "requests" ? requests : WORKSPACE_PAGES.has(id) && (ids?.includes(id) ?? true));
  return WORKSPACE_MENU.flatMap((e) => {
    if (!e.pages) return may(e.id) ? [e] : [];
    const pages = e.pages.filter((p) => may(p.id));
    if (pages[0]) return [{ ...e, path: pages[0].path, pages }];
    return e.id === "admin" && org ? [{ id: e.id, icon: e.icon, path: "/people", group: e.group, root: "/org" }] : [];
  });
}

/**
 * Every page as an entry of its own, for the palette: a person looks for "Alerts", not for the entry it is under. An
 * entry with a root of its own is left out, as the palette opens the pages of one workspace.
 */
export function flatPages(entries: readonly MenuEntry[]): MenuEntry[] {
  return entries
    .filter((e) => e.root === undefined)
    .flatMap((e) => e.pages?.map((p) => ({ id: p.id, icon: p.icon ?? e.icon, path: p.path, group: e.group })) ?? [e]);
}

/** The `/me` menu: what a person has of their own. */
export const ME_MENU: readonly MenuEntry[] = [
  { id: "profile", icon: "user", path: "", group: "work" },
  { id: "tokens", icon: "key", path: "/tokens", group: "work" },
];

/** The root of an area's query keys. */
export function keyRootOf(area: Area): readonly string[] {
  if (area.kind === "workspace") return keys.workspace(area.ws);
  return area.kind === "org" ? keys.org() : keys.me();
}

/** The base path of a workspace's pages (`/w/acme`), before the console's own base is applied. */
export function workspaceBase(ws: string): string {
  return `/w/${encodeURIComponent(ws)}`;
}

/**
 * The entry of `entries` a path is under (`/w/acme/sql/x` under `/w/acme` -> sql), for `aria-current`; the base
 * itself is the entry whose path is empty, if there is one. `rooted` turns a path of the console into an address, for
 * the pages an entry has outside the base. Two entries can stand on one page, apart by its query (`/access` and
 * `/access?tab=requests`): the one `search` names wins, then the one without a query, then the other.
 */
export function currentEntry(
  pathname: string,
  base: string,
  entries: readonly MenuEntry[],
  rooted: (path: string) => string = (path) => path,
  search = "",
): string | undefined {
  if (pathname === base || pathname === `${base}/`) return entries.find((e) => e.path === "")?.id;
  const under = (at: string) => pathname === at || pathname.startsWith(`${at}/`);
  const asked = new URLSearchParams(search);
  let plain: string | undefined;
  let other: string | undefined;
  for (const e of entries) {
    const root = e.root === undefined ? base : rooted(e.root);
    const own = [e.path, ...(e.pages ?? []).map((p) => p.path), ...(e.under ?? [])].filter((p) => p !== "");
    for (const at of [...own.map((p) => root + p), ...(e.also ?? []).map(rooted)]) {
      const [path = at, query] = at.split("?", 2);
      if (!under(path)) continue;
      if (query === undefined) plain ??= e.id;
      else if ([...new URLSearchParams(query)].every(([key, value]) => asked.get(key) === value)) return e.id;
      else other ??= e.id;
    }
  }
  return plain ?? other;
}
