// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The computes pages' reads as query options, keyed under the workspace, so `compute.state` on the workspace
// stream refreshes them all.
import { ApiError, api, body } from "#lib/api/client.ts";
import { frameKeys as keys } from "#lib/frame-query.ts";

/** The sessions tab polls every 10 s while the page is visible. */
export const SESSIONS_POLL_MS = 10_000;

type Page<T> = { items: T[]; next_page_token?: string | null };

/** `400 invalid_request` naming `page_token`: the member that token belongs to was replaced. */
const isStaleToken = (e: unknown) =>
  e instanceof ApiError &&
  e.status === 400 &&
  Array.isArray(e.body?.details) &&
  e.body.details.some((d) => d.field === "page_token");

/** Every page of a list; a page token gone stale starts it again from the first page, once. */
async function allPages<T>(
  read: (page: { page_size: string; page_token?: string }) => Promise<Page<T>>,
  restarts = 1,
): Promise<{ items: T[] }> {
  const items: T[] = [];
  let page_token: string | undefined;
  try {
    do {
      const page = await read({ page_size: "200", page_token });
      items.push(...page.items);
      page_token = page.next_page_token ?? undefined;
    } while (page_token);
  } catch (e) {
    if (page_token && restarts > 0 && isStaleToken(e)) return allPages(read, restarts - 1);
    throw e;
  }
  return { items };
}

/** Every page of a workspace's computes (500 job computes at once), so the
 * count, the name filter and the picker see each one. */
const allComputes = (ws: string, usable: boolean) =>
  allPages(async (page) =>
    body(
      await api.GET("/api/v1/w/{ws}/computes", {
        params: { path: { ws }, query: { ...(usable ? { usable: "1" } : {}), ...page } },
      }),
    ),
  );

export const computesQuery = (ws: string) => ({
  queryKey: keys.computes(ws),
  queryFn: () => allComputes(ws, false),
});

/** The frame's compute picker: the computes the person may `USE`. */
export const usableComputesQuery = (ws: string) => ({
  queryKey: keys.usableComputes(ws),
  queryFn: () => allComputes(ws, true),
});

export const computeQuery = (ws: string, compute: string) => ({
  queryKey: keys.compute(ws, compute),
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/computes/{compute}", { params: { path: { ws, compute } } })),
});

/**
 * The id `compute.default` names, or null when the workspace sets none or the read fails: the pickers then go on
 * without it (picker.ts), so a failed read never stops a run.
 */
export const defaultComputeQuery = (ws: string) => ({
  queryKey: keys.defaultCompute(ws),
  queryFn: async (): Promise<string | null> => {
    try {
      const s = body(
        await api.GET("/api/v1/w/{ws}/settings/{key}", { params: { path: { ws, key: "compute.default" } } }),
      );
      return typeof s.value === "string" ? s.value : null;
    } catch {
      return null;
    }
  },
});

export const computeSizesQuery = (ws: string) => ({
  queryKey: keys.computeSizes(ws),
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/compute-sizes", { params: { path: { ws } } })),
  staleTime: 5 * 60_000, // install set-up, read from platformd.toml at start
});

export const computeSessionsQuery = (ws: string, compute: string, enabled: boolean) => ({
  queryKey: keys.computeSessions(ws, compute),
  queryFn: () =>
    allPages(async (query) =>
      body(await api.GET("/api/v1/w/{ws}/computes/{compute}/sessions", { params: { path: { ws, compute }, query } })),
    ),
  enabled,
  refetchInterval: SESSIONS_POLL_MS,
  refetchIntervalInBackground: false,
  staleTime: 0,
});

export const computeEventsQuery = (ws: string, compute: string, enabled: boolean) => ({
  queryKey: keys.computeEvents(ws, compute),
  queryFn: async () =>
    body(
      await api.GET("/api/v1/w/{ws}/computes/{compute}/events", {
        params: { path: { ws, compute }, query: { page_size: "50" } },
      }),
    ),
  enabled,
});

/** The workload tab reads the engine's resource groups every 10 s while visible, as the sessions tab does. */
export const computeWorkloadQuery = (ws: string, compute: string, enabled: boolean) => ({
  queryKey: keys.computeWorkload(ws, compute),
  queryFn: () =>
    allPages(async (query) =>
      body(await api.GET("/api/v1/w/{ws}/computes/{compute}/workload", { params: { path: { ws, compute }, query } })),
    ),
  enabled,
  refetchInterval: SESSIONS_POLL_MS,
  refetchIntervalInBackground: false,
  staleTime: 0,
});

/** The advisor tab reads the engine's query history: when it opens and when asked to, never on a timer. */
export const computeAdviceQuery = (ws: string, compute: string, enabled: boolean) => ({
  queryKey: keys.computeAdvice(ws, compute),
  queryFn: async () =>
    body(await api.GET("/api/v1/w/{ws}/computes/{compute}/advice", { params: { path: { ws, compute } } })),
  enabled,
  refetchOnWindowFocus: false,
  refetchOnReconnect: false,
});

export const computeCapabilitiesQuery = (ws: string, compute: string) => ({
  queryKey: keys.computeCapabilities(ws, compute),
  queryFn: async () =>
    body(await api.GET("/api/v1/w/{ws}/computes/{compute}/capabilities", { params: { path: { ws, compute } } })),
  staleTime: 5 * 60_000,
});
