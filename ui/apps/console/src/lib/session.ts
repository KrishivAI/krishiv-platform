// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The reads every signed-in page shares: `me` in the frame's layout, the workspaces for the switcher, and
// `me/capabilities` once per workspace. Query options, so a `load` can prefetch the same entry a component reads.
import { api, body, workspaceIds } from "./api/client";
import { frameKeys as keys } from "./frame-query";

export const meQuery = () => ({
  queryKey: keys.me(),
  queryFn: async () => body(await api.GET("/api/v1/me")),
});

export const workspacesQuery = () => ({
  queryKey: keys.workspaces(),
  // The switcher shows the first page (100); a person in more uses search (TODO(UI-F): "All workspaces" page).
  queryFn: () => {
    // The names may have moved between workspaces since the client's own list: both are read anew together.
    workspaceIds.forget();
    return api.GET("/api/v1/org/workspaces", { params: { query: { page_size: "100" } } }).then(body);
  },
});

export const capabilitiesQuery = (ws: string) => ({
  queryKey: keys.capabilities(ws),
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/me/capabilities", { params: { path: { ws } } })),
  staleTime: Infinity, // once per workspace; a sign-out or a workspace change drops it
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
