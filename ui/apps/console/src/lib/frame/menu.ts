// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The menus of the frame: the workspace menu in its groups' order, each entry shown only when the capability report
// names it (hidden means absent, X8), paths under `/w/{ws}`; the Admin area's menu, shown whole, as only an organization
// administrator gets that area (`routes/(app)/org/+layout.svelte`), paths under `/org` (its entries are in `admin.ts`).
import { TABLE_LOADS_SERVED } from "#lib/catalog/served.ts";
import { frameKeys as keys } from "#lib/frame-query.ts";
import { ACCESS_REQUESTS_SERVED } from "#lib/requests/served.ts";
import type { IconName } from "#lib/ui/icons.ts";

/** A palette command. */
export type Command = { id: string; label: string; /** Said beside the label. */ kind?: string; run: () => void };

/** Where a frame is: one workspace, the Admin area of the organization (`/org`) or the person's own pages (`/me`). */
export type Area =
  | { kind: "workspace"; ws: string }
  | { kind: "org"; menu: readonly MenuEntry[]; label: (id: string) => string }
  | { kind: "me" };

/** The menu's groups; `home`, `work` and `admin` have no heading. */
export type Group = "home" | "explore" | "build" | "operate" | "manage" | "work" | "admin";

/** A page of an entry that has several (its tabs); `id` is the capability report's. */
export type MenuPage = { id: string; path: string };

/** `pages`: the tabs of an entry that has several; `under`: other addresses the entry stands for. */
export type MenuEntry = {
  id: string;
  icon: IconName;
  path: string;
  group: Group;
  pages?: readonly MenuPage[];
  under?: readonly string[];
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
  {
    id: "access",
    icon: "shield",
    path: "/access",
    group: "manage",
    pages: [
      { id: "access", path: "/access" },
      { id: "approvals", path: "/approvals" },
    ],
  },
  { id: "usage", icon: "usage", path: "/usage", group: "manage" },
  { id: "audit", icon: "audit", path: "/audit", group: "manage" },
  { id: "settings", icon: "sliders", path: "/settings", group: "manage" },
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
 * The access requests, for a person who may not open the rest of Access: whoever manages one object answers its
 * requests, and whoever asked reads the answer there.
 */
const REQUESTS_PAGE: MenuPage = { id: "requests", path: "/access?tab=requests" };

/**
 * The workspace menu for a capability report's pages; `undefined` is a server without the report: every page of this
 * build. An entry with several pages shows while one of them does, and opens the first.
 */
export function shownMenu(ids: readonly string[] | undefined, requests: boolean = ACCESS_REQUESTS_SERVED): MenuEntry[] {
  const may = (id: string) => WORKSPACE_PAGES.has(id) && (ids?.includes(id) ?? true);
  // A report without any page is one that is not read yet.
  const requestsOnly = requests && ids !== undefined && ids.length > 0 && !may("access");
  return WORKSPACE_MENU.flatMap((e) => {
    if (!e.pages) return may(e.id) ? [e] : [];
    const pages = e.pages.filter((p) => may(p.id));
    if (e.id === "access" && requestsOnly) pages.unshift(REQUESTS_PAGE);
    return pages[0] ? [{ ...e, path: pages[0].path, pages }] : [];
  });
}

/** Every page as an entry of its own, for the palette: a person looks for "Alerts", not for the entry it is under. */
export function flatPages(entries: readonly MenuEntry[]): MenuEntry[] {
  return entries.flatMap((e) => e.pages?.map((p) => ({ id: p.id, icon: e.icon, path: p.path, group: e.group })) ?? [e]);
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
 * itself is the entry whose path is empty, if there is one.
 */
export function currentEntry(pathname: string, base: string, entries: readonly MenuEntry[]): string | undefined {
  if (pathname !== base && !pathname.startsWith(`${base}/`)) return undefined;
  const rest = pathname.slice(base.length);
  if (rest === "" || rest === "/") return entries.find((e) => e.path === "")?.id;
  const at = (p: string) => p !== "" && (rest === p || rest.startsWith(`${p}/`));
  return entries.find((e) =>
    [e.path, ...(e.pages ?? []).map((p) => p.path), ...(e.under ?? [])].some((p) => at(p.split("?", 1)[0] ?? p)),
  )?.id;
}
