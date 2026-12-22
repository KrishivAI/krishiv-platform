// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The calls of access requests, and the length of the message that goes along.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { kindOf, verbsOf, type Level } from "#lib/share/levels.ts";

export type AccessRequest = components["schemas"]["AccessRequest"];

export const MESSAGE_MAX = 500;
/** Characters as the server counts them: an emoji is one, not the two units of a JavaScript string. */
export const lengthOf = (message: string): number => [...message].length;

/** `access_request` is the subject type of `access_request.*`, so an event reads the list again. */
export const requestsKey = (ws: string) => ["w", ws, "access_request", "list"] as const;

export const requestsQuery = (ws: string) => ({
  queryKey: requestsKey(ws),
  queryFn: async ({ pageParam }: { pageParam: string }) =>
    body(
      await api.GET("/api/v1/w/{ws}/access-requests", {
        params: { path: { ws }, query: { ...(pageParam && { page_token: pageParam }) } },
      }),
    ),
  initialPageParam: "",
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token,
});

export const askFor = async (ws: string, object: string, level: Level, message: string) =>
  body(
    await api.POST("/api/v1/w/{ws}/access-requests", {
      params: { path: { ws } },
      body: { object, verbs: [...verbsOf(kindOf(object), level)], message },
    }),
  );

export const approve = async (ws: string, request: string, verbs: string[]) =>
  body(
    await api.POST("/api/v1/w/{ws}/access-requests/{request}:approve", {
      params: { path: { ws, request } },
      body: { verbs },
    }),
  );

export const decline = async (ws: string, request: string) =>
  body(await api.POST("/api/v1/w/{ws}/access-requests/{request}:decline", { params: { path: { ws, request } } }));
