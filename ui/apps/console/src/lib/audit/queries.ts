// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The audit trail's reads. Each page read of other people's records is recorded on the server, so nothing here reads
// on its own: no interval, no read on focus, reconnect or an event, no automatic retry.
import { api, body } from "#lib/api/client.ts";
import { keys } from "#lib/query.ts";
import { paramsOf, type AuditFilters, type AuditPage } from "./model.ts";

/** Reads one page of a trail: a workspace's, or the organization's. */
export type ReadPage = (query: ReturnType<typeof paramsOf>, page_token: string | undefined) => Promise<AuditPage>;

const ONCE = {
  staleTime: Infinity,
  refetchOnMount: false,
  refetchOnWindowFocus: false,
  refetchOnReconnect: false,
  refetchInterval: false,
  retry: false,
} as const;

export const workspacePage =
  (ws: string): ReadPage =>
  async (query, page_token) =>
    body(
      await api.GET("/api/v1/w/{ws}/audit", {
        params: { path: { ws }, query: { ...query, page_token } },
      }),
    );

/** `reads` counts the presses of Read again: each one is a read of its own. */
export const trailQuery = (scope: string, read: ReadPage, f: AuditFilters, asOf: number, reads: number) => ({
  ...ONCE,
  queryKey: keys.auditSearch(scope, { ...f, asOf, reads }),
  queryFn: ({ pageParam }: { pageParam: string | undefined }) => read(paramsOf(f, asOf), pageParam),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: AuditPage) => last.next_page_token || undefined,
});

/** The actions the server can record, for the suggestions; a record may name one that is not in it. */
export const actionsQuery = () => ({
  ...ONCE,
  queryKey: keys.auditActions(),
  queryFn: async () => body(await api.GET("/api/v1/audit/actions")).actions,
});
