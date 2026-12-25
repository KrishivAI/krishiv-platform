// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The menus of the frame: the workspace menu in its groups' order, each entry shown only when the capability report
// names it (hidden means absent, X8), paths under `/w/{ws}`; the Admin area's menu, shown whole, as only an organization
// administrator gets that area (`routes/(app)/org/+layout.svelte`), paths under `/org` (its entries are in `admin.ts`).
import { TABLE_LOADS_SERVED } from "#lib/catalog/served.ts";
import { frameKeys as keys } from "#lib/frame-query.ts";
import type { IconName } from "#lib/ui/icons.ts";

/** A palette command. */
export type Command = { id: string; label: string; run: () => void };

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

/** The groups of "+ New", in order. */
export const NEW_GROUPS = ["explore", "data", "run"] as const;
export type NewGroup = (typeof NEW_GROUPS)[number];

/**
 * What the page a person is on hands to the page "+ New" opens: `from`, a table to start from, or `into`, the schema
 * the new object goes to. Both are dotted names, as `addressName` writes them, in the address (`?from=`, `?into=`).
 */
export type Origin = { from?: string; into?: string };

/** "+ New": each entry only with the right to create it; `create` is the capability report's kind. */
export type NewEntry = { create: string; path: string; group: NewGroup; takes?: keyof Origin };
export const NEW_MENU: readonly NewEntry[] = [
  { create: "query", path: "/sql", group: "explore", takes: "from" },
  { create: "notebook", path: "/files?new=notebook", group: "explore", takes: "from" },
  { create: "dashboard", path: "/dashboards?new=dashboard", group: "explore", takes: "from" },
  { create: "file", path: "/files?new=file", group: "explore" },
  { create: "ingest", path: "/ingest/new", group: "data", takes: "into" },
  { create: "table", path: "/catalog/__new-table", group: "data", takes: "into" },
  { create: "catalog", path: "/catalog?new=catalog", group: "data" },
  { create: "connection", path: "/catalog/__connect", group: "data" },
  { create: "job", path: "/jobs/new", group: "run", takes: "from" },
  { create: "pipeline", path: "/pipelines/new", group: "run", takes: "from" },
  { create: "alert", path: "/alerts/new", group: "run", takes: "from" },
  { create: "compute", path: "/computes/new", group: "run" },
];

/** The "+ New" kinds whose page reads its `takes` parameter. Add a kind here with the page that reads it. */
export const FILLED_IN: ReadonlySet<string> = new Set(["table"]);

/** What an entry takes from the page a person is on, or nothing when its page would not read it. */
export function takenBy(e: NewEntry, origin: Origin): string | undefined {
  return e.takes && FILLED_IN.has(e.create) ? origin[e.takes] : undefined;
}

/** The address an entry opens, with what it takes from the page a person is on. */
export function newPath(e: NewEntry, origin: Origin): string {
  const name = takenBy(e, origin);
  if (!e.takes || name === undefined) return e.path;
  return `${e.path}${e.path.includes("?") ? "&" : "?"}${e.takes}=${encodeURIComponent(name)}`;
}

/**
 * The workspace pages this console build has (a route under `routes/(app)/w/[ws]`). The capability report may name
 * an area whose page ships in a later release (pipelines): its entry
 * stays hidden, as a menu entry that leads to "Not found" would. Add an id here with its page.
 *
 * "jobs" has its pages but not its entry: the engine this release pins (`engine-version.toml`) cannot run a job's SQL
 * task. Row CN-E1, which moves the pin, puts "jobs" back here and "job" back in `NEW_PAGES`.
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
 * The "+ New" kinds whose page this console build has (see `WORKSPACE_PAGES`). "table" (Table from a file) has its
 * entry when the server loads a file into a table.
 */
export const NEW_PAGES: ReadonlySet<string> = new Set([
  "query",
  "dashboard",
  "connection",
  "alert",
  "compute",
  ...(TABLE_LOADS_SERVED ? ["table"] : []),
]);

/** The entries a capability report allows, in menu order; an id this console does not know is skipped. */
export function allowed<T>(entries: readonly T[], ids: readonly string[] | undefined, id: (e: T) => string): T[] {
  const set = new Set(ids ?? []);
  return entries.filter((e) => set.has(id(e)));
}

/** The entries that have a page in this console build. */
export function withPages<T>(entries: readonly T[], pages: ReadonlySet<string>, id: (e: T) => string): T[] {
  return entries.filter((e) => pages.has(id(e)));
}

/**
 * The workspace menu for a capability report's pages; `undefined` is a server without the report: every page of this
 * build. An entry with several pages shows while one of them does, and opens the first.
 */
export function shownMenu(ids: readonly string[] | undefined): MenuEntry[] {
  const may = (id: string) => WORKSPACE_PAGES.has(id) && (ids?.includes(id) ?? true);
  return WORKSPACE_MENU.flatMap((e) => {
    if (!e.pages) return may(e.id) ? [e] : [];
    const pages = e.pages.filter((p) => may(p.id));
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
  return entries.find((e) => [e.path, ...(e.pages ?? []).map((p) => p.path), ...(e.under ?? [])].some(at))?.id;
}
