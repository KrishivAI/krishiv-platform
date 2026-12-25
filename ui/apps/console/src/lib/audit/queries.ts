// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The audit trail's reads. Each page read of other people's records is recorded on the server, so nothing here reads
// on its own: no interval, no read on focus, reconnect or an event, no automatic retry.
import { api, body } from "#lib/api/client.ts";
import { paramsOf, type AuditFilters, type AuditPage } from "./model.ts";

/** Reads one page of a trail: a workspace's, the organization's, or the installation's. */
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

export const orgPage: ReadPage = async (query, page_token) =>
  body(await api.GET("/api/v1/org/audit", { params: { query: { ...query, page_token } } }));

/** The records of no organization, for the admins of a self-hosted install. */
export const installationPage: ReadPage = async (query, page_token) =>
  body(await api.GET("/api/v1/org/system/audit", { params: { query: { ...query, page_token } } }));

// The keys are here and not with the others in `query.ts`: no event refreshes them, so the frame need not load them.
// They are outside the workspace's root: a reload or a rename reads everything under that root again, and each read of
// other people's records leaves an audit record. `scope` is the workspace, "/org" or "/install" (no workspace can have
// those names).

/** `reads` counts the presses of Read again: each one is a read of its own. */
export const trailQuery = (scope: string, read: ReadPage, f: AuditFilters, asOf: number, reads: number) => ({
  ...ONCE,
  queryKey: ["audit", scope, { ...f, asOf, reads }] as const,
  queryFn: ({ pageParam }: { pageParam: string | undefined }) => read(paramsOf(f, asOf), pageParam),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: AuditPage) => last.next_page_token || undefined,
});

/** The actions the server can record, for the suggestions; a record may name one that is not in it. */
export const actionsQuery = () => ({
  ...ONCE,
  queryKey: ["audit-actions"] as const,
  queryFn: async () => body(await api.GET("/api/v1/audit/actions")).actions,
});
