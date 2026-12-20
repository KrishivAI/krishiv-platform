// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The menus of the frame: the workspace menu in the page map's order, each entry shown only when the capability report
// names it (hidden means absent, X8), paths under `/w/{ws}`; the organization menu, shown whole to an organization
// administrator and not at all to anyone else, paths under `/org`.
import { frameKeys as keys } from "#lib/frame-query.ts";
import type { IconName } from "#lib/ui/icons.ts";

/** A palette command. */
export type Command = { id: string; label: string; run: () => void };

/** Where a frame is: one workspace, the organization area (`/org`) or the person's own pages (`/me`). */
export type Area = { kind: "workspace"; ws: string } | { kind: "org" } | { kind: "me" };

export type MenuEntry = { id: string; icon: IconName; path: string; group: "work" | "admin" };

export const WORKSPACE_MENU: readonly MenuEntry[] = [
  { id: "home", icon: "home", path: "", group: "work" },
  { id: "catalog", icon: "db", path: "/catalog", group: "work" },
  { id: "sql", icon: "code", path: "/sql", group: "work" },
  { id: "files", icon: "folder", path: "/files", group: "work" },
  { id: "dashboards", icon: "dash", path: "/dashboards", group: "work" },
  { id: "alerts", icon: "bell", path: "/alerts", group: "work" },
  { id: "jobs", icon: "jobs", path: "/jobs", group: "work" },
  { id: "pipelines", icon: "pipe", path: "/pipelines", group: "work" },
  { id: "computes", icon: "cpu", path: "/computes", group: "work" },
  { id: "queries", icon: "hist", path: "/queries", group: "work" },
  { id: "access", icon: "shield", path: "/access", group: "admin" },
  { id: "audit", icon: "audit", path: "/audit", group: "admin" },
  { id: "usage", icon: "usage", path: "/usage", group: "admin" },
  { id: "settings", icon: "sliders", path: "/settings", group: "admin" },
];

/** "+ New": each entry only with the right to create it; `create` is the capability report's kind. */
export type NewEntry = { create: string; path: string };
export const NEW_MENU: readonly NewEntry[] = [
  { create: "query", path: "/sql" },
  { create: "notebook", path: "/files?new=notebook" },
  { create: "file", path: "/files?new=file" },
  { create: "job", path: "/jobs/new" },
  { create: "pipeline", path: "/pipelines/new" },
  { create: "compute", path: "/computes/new" },
  { create: "table", path: "/catalog/__new-table" },
  { create: "ingest", path: "/ingest/new" },
  { create: "catalog", path: "/catalog?new=catalog" },
  { create: "connection", path: "/catalog/__connect" },
];

/**
 * The workspace pages this console build has (a route under `routes/(app)/w/[ws]`). The capability report may name
 * an area whose page ships in a later release (files, pipelines, audit): its entry
 * stays hidden, as a menu entry that leads to "Not found" would. Add an id here with its page.
 *
 * "jobs" has its pages but not its entry: the server does not serve the job routes yet, so every request of those
 * pages fails. Row JB1-5, which mounts the routes, puts "jobs" back here and "job" back in `NEW_PAGES`.
 */
export const WORKSPACE_PAGES: ReadonlySet<string> = new Set([
  "home",
  "catalog",
  "sql",
  "dashboards",
  "alerts",
  "computes",
  "queries",
  "access",
  "usage",
  "settings",
]);

/**
 * The "+ New" kinds whose page this console build has (see `WORKSPACE_PAGES`). "table" (Table from a file) has its
 * page but not its entry: the engine cannot read a volume's file yet, so the page would only lead to an error. Add it
 * here, with the link on a volume's file rows, when the server loads a file into a table through a route of its own.
 */
export const NEW_PAGES: ReadonlySet<string> = new Set(["query", "compute", "connection"]);

/** The entries a capability report allows, in menu order; an id this console does not know is skipped. */
export function allowed<T>(entries: readonly T[], ids: readonly string[] | undefined, id: (e: T) => string): T[] {
  const set = new Set(ids ?? []);
  return entries.filter((e) => set.has(id(e)));
}

/** The entries that have a page in this console build. */
export function withPages<T>(entries: readonly T[], pages: ReadonlySet<string>, id: (e: T) => string): T[] {
  return entries.filter((e) => pages.has(id(e)));
}

/** The organization menu (open edition). Org audit joins with UI1-10. */
export const ORG_MENU: readonly MenuEntry[] = [
  { id: "people", icon: "user", path: "/people", group: "admin" },
  { id: "teams", icon: "users", path: "/teams", group: "admin" },
  { id: "service-principals", icon: "key", path: "/service-principals", group: "admin" },
  { id: "sign-in", icon: "lock", path: "/sign-in", group: "admin" },
];

/** The `/me` menu: what a person has of their own; also the organization area's menu for a person who is not an
 * organization administrator. */
export const ME_MENU: readonly MenuEntry[] = [
  { id: "profile", icon: "user", path: "", group: "work" },
  { id: "tokens", icon: "key", path: "/tokens", group: "work" },
];

/** An area's stream path and the root of the query keys its events invalidate (TA5.5). */
export function streamOf(area: Area): { path: string; keyRoot: readonly string[] } {
  switch (area.kind) {
    case "workspace":
      return { path: `/api/v1/w/${encodeURIComponent(area.ws)}/events`, keyRoot: keys.workspace(area.ws) };
    case "org":
      return { path: "/api/v1/org/events", keyRoot: keys.org() };
    default:
      return { path: "/api/v1/me/events", keyRoot: keys.me() };
  }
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
  return entries.find((e) => e.path && (rest === e.path || rest.startsWith(`${e.path}/`)))?.id;
}
