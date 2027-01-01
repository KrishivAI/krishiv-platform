// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The dashboard pages' calls: the list a page at a time, one dashboard, a run of its panels as the viewer, and each
// panel's statement and rows by the statement's id.
import { api, ApiError, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import type { Cell } from "#lib/sql/cells.ts";
import { rememberDashboardRuns } from "#lib/prefs.ts";
import { isTerminal } from "#lib/sql/statement.ts";
import { REFRESH_MS, type DashboardObject, type DashboardSummary, type Refresh, type Source } from "./document.ts";
import { followRuns } from "./follow.ts";
import type { Rows } from "./rows.ts";

type Statement = components["schemas"]["Statement"];
type RunDashboard = components["schemas"]["RunDashboard"];

const PAGE_SIZE = 50;
export type DashboardPage = { items: DashboardSummary[]; next_page_token?: string | null };

/** Every read of a workspace's dashboards starts with this key. */
export const dashboardsKey = (ws: string) => ["w", ws, "dashboard"] as const;

export const dashboardsQuery = (ws: string, mine: boolean) => ({
  queryKey: [...dashboardsKey(ws), "list", { mine }] as const,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }): Promise<DashboardPage> =>
    body(
      await api.GET("/api/v1/w/{ws}/dashboards", {
        params: {
          path: { ws },
          query: {
            page_size: PAGE_SIZE,
            ...(mine ? { created_by: "me" as const } : {}),
            ...(pageParam ? { page_token: pageParam } : {}),
          },
        },
      }),
    ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: DashboardPage) => last.next_page_token ?? undefined,
});

export const dashboardQuery = (ws: string, dashboard: string) => ({
  queryKey: [...dashboardsKey(ws), dashboard] as const,
  queryFn: async (): Promise<DashboardObject> =>
    body(await api.GET("/api/v1/w/{ws}/dashboards/{dashboard}", { params: { path: { ws, dashboard } } })),
});

/** Runs a dashboard's panels as the viewer, those the request names or all of them. Home then knows these
 * statements and, once the history has them, their queries. */
export async function runDashboard(ws: string, dashboard: string, request: RunDashboard) {
  const run = body(
    await api.POST("/api/v1/w/{ws}/dashboards/{dashboard}:run", {
      params: { path: { ws, dashboard } },
      body: request,
    }),
  );
  const statements = run.panels.flatMap((p) => (p.statement_id ? [p.statement_id] : []));
  rememberDashboardRuns(statements);
  void followRuns(ws, statements);
  return run;
}

/**
 * A run of the panels for the choices made. It starts statements on the viewer's compute, so it runs on open, on a
 * changed choice, on Refresh and at the document's own interval while the page is in sight, never on a refocus.
 */
export const runQuery = (
  ws: string,
  dashboard: string,
  o: { version: number | undefined; refresh: Refresh; enabled: boolean; request: RunDashboard },
) => ({
  queryKey: [...dashboardsKey(ws), dashboard, "run", o.version, o.request] as const,
  queryFn: () => runDashboard(ws, dashboard, o.request),
  enabled: o.enabled,
  // Stale at once, so that a cached run of the same choices is shown but not kept: open and a changed choice run again.
  staleTime: 0,
  gcTime: 5 * 60_000,
  refetchInterval: REFRESH_MS[o.refresh],
  refetchIntervalInBackground: false,
  refetchOnWindowFocus: false,
  refetchOnReconnect: false,
  retry: false,
});

/** The class of a statement that did something else than read tables, where only that is allowed. */
export const NOT_A_READ = "KRISHIV_STATEMENT_READ_ONLY";

/** Whether a run was refused because the dashboard has a newer version than the one it names. */
export const savedSince = (error: unknown): boolean => error instanceof ApiError && error.status === 412;

/** A panel's statement, read often at first, as most panels answer from the cache, then every 2 s. */
export const panelStatementQuery = (ws: string, id: string | undefined) => ({
  queryKey: [...dashboardsKey(ws), "statement", id ?? ""] as const,
  queryFn: async (): Promise<Statement> =>
    body(await api.GET("/api/v1/w/{ws}/statements/{statement}", { params: { path: { ws, statement: id ?? "" } } })),
  enabled: id !== undefined,
  staleTime: Infinity,
  refetchOnWindowFocus: false,
  refetchInterval: (q: { state: { data?: Statement; dataUpdateCount: number } }) =>
    isTerminal(q.state.data?.state) ? false : q.state.dataUpdateCount < 8 ? 250 : 2_000,
  retry: false,
});

/** Whether a statement's rows are no longer kept. */
export const expired = (error: unknown): boolean =>
  error instanceof ApiError && (error.status === 404 || error.status === 410);

/** A panel's rows, up to `most`, then no further page. The rows before them stay until these are there; where the
 * panel can get another source, `keptRows` keeps them. */
export const panelRowsQuery = (ws: string, id: string | undefined, most: number, enabled: boolean) => ({
  queryKey: [...dashboardsKey(ws), "rows", id ?? "", most] as const,
  queryFn: async (): Promise<Rows> => {
    const held: Rows = { columns: [], rows: [], more: false };
    let token: string | undefined;
    do {
      const page = body(
        await api.GET("/api/v1/w/{ws}/statements/{statement}/result", {
          params: { path: { ws, statement: id ?? "" }, query: token ? { page_token: token } : {} },
          headers: { Accept: "application/json" },
        }),
      ) as components["schemas"]["ResultPage"];
      held.columns = page.columns;
      for (const row of page.rows) held.rows.push(row as Cell[]);
      token = page.next_page_token ?? undefined;
    } while (token !== undefined && held.rows.length < most);
    held.more = token !== undefined || held.rows.length > most;
    held.rows.length = Math.min(held.rows.length, most);
    return held;
  },
  enabled: enabled && id !== undefined,
  placeholderData: (before: Rows | undefined) => before,
  staleTime: Infinity,
  gcTime: 5 * 60_000,
  refetchOnWindowFocus: false,
  refetchOnReconnect: false,
  retry: false,
});

const sourceKey = (s: Source) => (s.type === "saved_query" ? `query ${s.name}` : s.type);

/** What a statement was read for; `saved`: the state of the saved query that ran, where that is known. */
type RanOf = { source: string; saved: string | undefined };

/**
 * For a panel that can get another source: its last rows stay while newer ones of the same source are on their way, a
 * saved query by its name or the SQL of the panel, and never those of another query. A name can come to mean another
 * query, so where both runs say which state of it they ran, the two must be one; `""` is a run that does not know it yet,
 * and keeps none.
 */
export function keptRows() {
  /** What each statement was first read for: of the newest and of the one whose rows may stay, not of all before. */
  let ranOf: Record<string, RanOf> = {};
  return {
    /** What `panelRowsQuery` keeps for statement `id`, run for `source`. */
    of(id: string | undefined, source: Source, saved?: string) {
      const now: RanOf = { source: sourceKey(source), saved };
      if (id) ranOf[id] ??= now;
      return (before: Rows | undefined, last?: { queryKey: readonly unknown[] }) => {
        const shown = String(last?.queryKey.at(-2));
        ranOf = Object.fromEntries(Object.entries(ranOf).filter(([one]) => one === id || one === shown));
        const ran = ranOf[shown];
        if (ran?.source !== now.source) return undefined;
        return ran.saved !== undefined && now.saved !== undefined && ran.saved !== now.saved ? undefined : before;
      };
    },
    /** The panel's text is now that of `source`: the rows are its own. */
    becomes(id: string, source: Source) {
      ranOf[id] = { source: sourceKey(source), saved: undefined };
    },
  };
}
