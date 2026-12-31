// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The menu of the frame, the same on every page: each entry shown only when the capability report names it (hidden
// means absent, X8), paths under `/w/{ws}`. Its last entry, "Settings", leads to the pages about the workspace and the
// organization, whose own menu is in `admin-area.ts`. The pages of the organization, paths under `/org`, have their
// entries in `admin.ts`.
import { TABLE_LOADS_SERVED } from "#lib/catalog/served.ts";
import { frameKeys as keys } from "#lib/frame-query.ts";
import { ACCESS_REQUESTS_SERVED } from "#lib/requests/served.ts";
import type { IconName } from "#lib/ui/icons.ts";

/** A palette command. */
export type Command = { id: string; label: string; /** Said beside the label. */ kind?: string; run: () => void };

/** Where a frame is: one workspace, the settings of the organization (`/org`) or the person's own pages (`/me`). */
export type Area = { kind: "workspace"; ws: string } | { kind: "org" } | { kind: "me" };

/** The groups of the settings' menu. */
export type Group = "people" | "operate" | "manage";

/** A page of an entry that has several; `id` is the capability report's. */
export type MenuPage = { id: string; path: string };

/**
 * `pages`: the pages of an entry that has several; `under`: other addresses the entry stands for. `root`: what `path` is
 * under when that is not the area's own (the settings hold pages of the workspace and of the organization); `also`:
 * other pages the entry stands for, each with its whole path.
 */
export type MenuEntry = {
  id: string;
  icon: IconName;
  path: string;
  group?: Group;
  pages?: readonly MenuPage[];
  under?: readonly string[];
  root?: string;
  also?: readonly string[];
};

export const WORKSPACE_MENU: readonly MenuEntry[] = [
  { id: "home", icon: "home", path: "" },
  {
    id: "data",
    icon: "db",
    path: "/catalog",
    pages: [
      { id: "catalog", path: "/catalog" },
      { id: "files", path: "/files" },
    ],
  },
  { id: "sql", icon: "code", path: "/sql", under: ["/notebooks"] },
  {
    id: "jobs",
    icon: "jobs",
    path: "/jobs",
    pages: [
      { id: "jobs", path: "/jobs" },
      { id: "pipelines", path: "/pipelines" },
    ],
    under: ["/projects"],
  },
  { id: "dashboards", icon: "dash", path: "/dashboards" },
  // Before Settings, whose pages share the address `/access`: what waits for a person's answer is not a setting.
  {
    id: "activity",
    icon: "pulse",
    path: "/activity",
    pages: [
      { id: "activity", path: "/activity" },
      { id: "queries", path: "/queries" },
      { id: "runs", path: "/runs" },
      { id: "alerts", path: "/alerts" },
      { id: "requests", path: "/access?tab=requests" },
      { id: "monitoring", path: "/monitoring" },
    ],
    // The changes that agents ask for are among the requests; each has a page of its own.
    under: ["/approvals"],
  },
  {
    id: "admin",
    icon: "sliders",
    path: "/access",
    pages: [
      { id: "access", path: "/access" },
      { id: "usage", path: "/usage" },
      { id: "audit", path: "/audit" },
      { id: "settings", path: "/settings" },
      { id: "computes", path: "/computes" },
    ],
  },
];

/** The entries a phone's bottom bar has room for; the others are behind "More". */
export const ON_PHONE: ReadonlySet<string> = new Set(["home", "data", "sql", "jobs"]);

/** The pages of the Activity entry whose rows its first page, `/activity`, shows together. */
const IN_ACTIVITY: ReadonlySet<string> = new Set(["queries", "runs", "alerts", "requests"]);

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
 */
export const WORKSPACE_PAGES: ReadonlySet<string> = new Set([
  "home",
  "catalog",
  "sql",
  "files",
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
 * are in this workspace's settings; the entry then leads there also without a workspace page of that area.
 */
export function shownMenu(
  ids: readonly string[] | undefined,
  requests: boolean = ACCESS_REQUESTS_SERVED,
  org = false,
): MenuEntry[] {
  if (ids?.length === 0) return [];
  const may = (id: string): boolean => {
    if (id === "requests") return requests;
    // Together they are worth a page where there is more than one of them.
    if (id === "activity") return [...IN_ACTIVITY].filter(may).length > 1;
    const area = id === "runs" ? "jobs" : id;
    return WORKSPACE_PAGES.has(area) && (ids?.includes(area) ?? true);
  };
  return WORKSPACE_MENU.flatMap((e) => {
    if (!e.pages) return may(e.id) ? [e] : [];
    const pages = e.pages.filter((p) => may(p.id));
    if (pages[0]) return [{ ...e, path: pages[0].path, pages }];
    return e.id === "admin" && org ? [{ id: e.id, icon: e.icon, path: "/people", root: "/org" }] : [];
  });
}

/**
 * Every page as an entry of its own, for the palette: a person looks for "Alerts", not for the entry it is under. An
 * entry with a root of its own is left out, as the palette opens the pages of one workspace.
 */
export function flatPages(entries: readonly MenuEntry[]): MenuEntry[] {
  return entries
    .filter((e) => e.root === undefined)
    .flatMap((e) => e.pages?.map((p) => ({ id: p.id, icon: e.icon, path: p.path })) ?? [e]);
}

/** The `/me` menu: what a person has of their own. */
export const ME_MENU: readonly MenuEntry[] = [
  { id: "profile", icon: "user", path: "" },
  { id: "tokens", icon: "key", path: "/tokens" },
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
 * itself is the entry whose path is empty, if there is one. Two entries can stand on one page, apart by the query
 * (`/access?tab=requests`, then `/access`): the one with a query comes first in the menu and is current where `search`
 * has it, or where no other entry has the page. The settings' own entries: `adminCurrent` (`admin-area.ts`).
 */
export function currentEntry(
  pathname: string,
  base: string,
  entries: readonly MenuEntry[],
  search = "",
): string | undefined {
  if (!pathname.startsWith(base)) return undefined;
  const rest = pathname.slice(base.length);
  if (rest === "" || rest === "/") return entries.find((e) => e.path === "")?.id;
  const hit = (asked: boolean) =>
    entries.find((e) =>
      [e.path, ...(e.pages ?? []).map((p) => p.path), ...(e.under ?? [])].some((p) => {
        const [at, query] = p.split("?");
        return at && (rest === at || rest.startsWith(`${at}/`)) && (!asked || !query || search.includes(query));
      }),
    )?.id;
  return hit(true) ?? hit(false);
}
