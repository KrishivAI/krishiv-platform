// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The alert pages' calls: the list and the evaluations a page at a time, one alert, the version of a saved query an
// alert holds, and the changes, each with the version it was read at.
import { api, body, ifMatch } from "#lib/api/client.ts";
import type { components, paths } from "#lib/api/schema.gen.ts";
import type { AlertEvaluation, AlertObject, Raw } from "./document.ts";

const PAGE_SIZE = 50;
/** An alert that is on is read again this often while its page is in sight; it is evaluated once a minute at most. */
const POLL_MS = 60_000;

export type AlertPage = { items: AlertObject[]; next_page_token?: string | null };
export type EvaluationPage = { items: AlertEvaluation[]; next_page_token?: string | null };

/** Every read of a workspace's alerts starts with this key. */
export const alertsKey = (ws: string) => ["w", ws, "alert"] as const;
export const alertKey = (ws: string, alert: string) => [...alertsKey(ws), "one", alert] as const;

export const alertsQuery = (ws: string, mine: boolean) => ({
  queryKey: [...alertsKey(ws), "list", { mine }] as const,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }): Promise<AlertPage> =>
    body(
      await api.GET("/api/v1/w/{ws}/alerts", {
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
  getNextPageParam: (last: AlertPage) => last.next_page_token ?? undefined,
});

export const alertQuery = (ws: string, alert: string) => ({
  queryKey: alertKey(ws, alert),
  queryFn: async (): Promise<AlertObject> =>
    body(await api.GET("/api/v1/w/{ws}/alerts/{alert}", { params: { path: { ws, alert } } })),
});

/** The alert's page: it follows the state while the alert is on. */
export const liveAlertQuery = (ws: string, alert: string) => ({
  ...alertQuery(ws, alert),
  refetchInterval: (q: { state: { data: AlertObject | undefined } }) => (q.state.data?.enabled ? POLL_MS : false),
});

export const evaluationsQuery = (ws: string, alert: string, live: boolean) => ({
  queryKey: [...alertKey(ws, alert), "evaluations"] as const,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }): Promise<EvaluationPage> =>
    body(
      await api.GET("/api/v1/w/{ws}/alerts/{alert}/evaluations", {
        params: {
          path: { ws, alert },
          query: { page_size: PAGE_SIZE, ...(pageParam ? { page_token: pageParam } : {}) },
        },
      }),
    ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: EvaluationPage) => last.next_page_token ?? undefined,
  refetchInterval: live ? POLL_MS : (false as const),
});

/** A version of a saved query never changes. */
export const queryVersionQuery = (ws: string, query: string, number: number) => ({
  queryKey: ["w", ws, "saved-query", "version", query, number] as const,
  queryFn: async (): Promise<components["schemas"]["SavedQueryVersion"]> =>
    body(
      await api.GET("/api/v1/w/{ws}/saved-queries/{saved_query}/versions/{number}", {
        params: { path: { ws, saved_query: query, number: String(number) } },
      }),
    ),
  staleTime: Number.POSITIVE_INFINITY,
});

type Sent = paths["/api/v1/w/{ws}/alerts"]["post"]["requestBody"]["content"]["application/json"]["document"];
/** The form keeps the document as it was read, fields it does not know included, so that a save loses nothing. */
const sent = (doc: Raw) => doc as unknown as Sent;

/** `queryVersion` is the version of the saved query the form showed: the server refuses any other. */
export const createAlert = async (ws: string, name: string, doc: Raw, queryVersion: number): Promise<AlertObject> =>
  body(
    await api.POST("/api/v1/w/{ws}/alerts", {
      params: { path: { ws } },
      body: { name, document: sent(doc), saved_query_version: queryVersion },
    }),
  );

type At = Pick<AlertObject, "id" | "version">;

export const saveAlert = async (
  ws: string,
  at: At,
  o: { doc: Raw; queryVersion: number; note: string },
): Promise<AlertObject> =>
  body(
    await api.PATCH("/api/v1/w/{ws}/alerts/{alert}", {
      params: { path: { ws, alert: at.id }, header: ifMatch(at.version) },
      body: {
        document: sent(o.doc),
        saved_query_version: o.queryVersion,
        ...(o.note.trim() ? { note: o.note.trim() } : {}),
      },
    }),
  );

export const setEnabled = async (ws: string, at: At, enabled: boolean): Promise<AlertObject> =>
  body(
    await api.PATCH("/api/v1/w/{ws}/alerts/{alert}", {
      params: { path: { ws, alert: at.id }, header: ifMatch(at.version) },
      body: { enabled },
    }),
  );

export const removeAlert = async (ws: string, at: At): Promise<void> => {
  // A 204: there is no body to read, and a refusal throws.
  await api.DELETE("/api/v1/w/{ws}/alerts/{alert}", {
    params: { path: { ws, alert: at.id }, header: ifMatch(at.version) },
  });
};

/** Runs the alert once as the caller. It changes no state. */
export const evaluateAlert = async (ws: string, alert: string): Promise<AlertEvaluation> =>
  body(await api.POST("/api/v1/w/{ws}/alerts/{alert}:evaluate", { params: { path: { ws, alert } } }));
