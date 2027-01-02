// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The reads every signed-in page shares: `me` in the frame's layout, the workspaces a person can open, and
// `me/capabilities` once per workspace. Query options, so a `load` can prefetch the same entry a component reads.
import { api, body, workspaceIds } from "./api/client";
import type { components } from "./api/schema.gen";
import { frameKeys as keys, readMe } from "./frame-query";

export const meQuery = () => ({
  queryKey: keys.me(),
  queryFn: readMe,
  // Another tab may have signed in somebody else a moment ago: asked at each return, however new the last answer is.
  refetchOnWindowFocus: "always" as const,
});

export const workspacesQuery = () => ({
  queryKey: keys.workspaces(),
  // The first page (100); a person in more uses search (TODO(UI-F): "All workspaces" page).
  queryFn: () => {
    // The names may have moved between workspaces since the client's own list: both are read anew together.
    workspaceIds.forget();
    return api.GET("/api/v1/org/workspaces", { params: { query: { page_size: "100" } } }).then(body);
  },
});

/** The report of `me/capabilities` as the frame and the pages read it. */
export interface Capabilities {
  /** The menu entries the caller may open, by id. */
  menu: string[];
  /** The kinds the caller may create; `query` and `table` for whoever may open the page they start from. */
  create: string[];
  /** The kinds this release can create and the caller may not. A kind in neither list is not in this release. */
  refused: string[];
  /** The computes whose queries of everyone the caller may read. Absent: none. */
  monitor?: string[];
}

/**
 * What the report names no verb for: a query is no object of the workspace, and a table is created in a schema, where
 * only that schema's grants decide. Each stands on the page it starts from, unless the report does name it.
 */
const BY_PAGE = [
  ["sql", "query"],
  ["catalog", "table"],
] as const;

export const capabilitiesOf = ({ verbs, pages, monitor }: components["schemas"]["Capabilities"]): Capabilities => ({
  menu: pages,
  create: [
    ...BY_PAGE.filter(([page, kind]) => pages.includes(page) && !(kind in verbs)).map(([, kind]) => kind),
    ...Object.keys(verbs).filter((kind) => verbs[kind]?.includes("CREATE")),
  ],
  refused: Object.keys(verbs).filter((kind) => !verbs[kind]?.includes("CREATE")),
  ...(monitor && { monitor }),
});

export const capabilitiesQuery = (ws: string) => ({
  queryKey: keys.capabilities(ws),
  queryFn: async () =>
    capabilitiesOf(body(await api.GET("/api/v1/w/{ws}/me/capabilities", { params: { path: { ws } } }))),
  staleTime: Infinity, // once per workspace; a sign-out or a workspace change drops it
});

/** The feature flags' values in the workspace, for `#lib/flags.ts`. */
export const workspaceFlagsQuery = (ws: string) => ({
  queryKey: keys.workspaceFlags(ws),
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/flags", { params: { path: { ws } } })).flags,
  staleTime: Infinity, // once per workspace, so a page does not change under its reader; a change made here drops it
});

/**
 * The workspace's id, for a plain link to the API (a download): the client's requests put it in by themselves. It
 * grows stale as other reads do, since a name can go to another workspace; asking again mostly costs no request.
 */
export const workspaceIdQuery = (ws: string) => ({
  queryKey: keys.workspaceId(ws),
  queryFn: () => workspaceIds.idOf(ws),
});

export const versionQuery = () => ({
  queryKey: keys.version(),
  queryFn: async () => body(await api.GET("/api/v1/version")),
  staleTime: Infinity,
});
