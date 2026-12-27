// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Result shares: the limits the form checks before the server does, the words for a share's state and end, and the
// queries the dialog, the lists and the reader's page use.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/resultshare.ts";
import { shareKeys } from "./keys.ts";

export type ResultShare = components["schemas"]["ResultShare"];

const HOUR = 3_600_000;
const DAY = 24 * HOUR;
/** The server's limits (krishiv-platform-catalog, result_shares). */
export const MOST_PEOPLE = 20;
export const MOST_ROWS = 100_000;
export const MOST_TITLE = 200;
export const DEFAULT_LIFE = 7 * DAY;
const LEAST_LIFE = HOUR;
const MOST_LIFE = 30 * DAY;
const POLL_MS = 2_000;

/** Whether a share may end at `at` when it starts at `now`. */
export const endAllowed = (at: number | undefined, now: number): at is number =>
  at !== undefined && at >= now + LEAST_LIFE && at <= now + MOST_LIFE;

/** Characters as the server counts them, not UTF-16 units. */
export const titleTooLong = (title: string): boolean => [...title].length > MOST_TITLE;

const STATES: Record<ResultShare["state"], () => string> = {
  copying: m.stateCopying,
  ready: m.stateReady,
  failed: m.stateFailed,
  ended: m.stateEnded,
};
export const stateWord = (s: ResultShare["state"]): string => STATES[s]();

const REASONS: Record<string, () => string> = {
  source_failed: m.whySource,
  KRISHIV_RESULT_SHARE_START_GONE: m.whyGone,
  storage_failed: m.whyStorage,
  store_failed: m.whyStorage,
  timed_out: m.whyTime,
  too_large: m.whyLarge,
  restored: m.whyRestored,
  ended: m.whyEnded,
  expired: m.whyExpired,
  nobody_left: m.whyNobody,
  sharer_gone: m.whySharer,
  switched_off: m.whyOff,
  workspace_closed: m.whyClosed,
};
/** Why a share failed or ended. An error class this file has no words for is named as it is. */
export function reasonText(share: Pick<ResultShare, "state" | "end_reason">): string {
  const reason = share.end_reason;
  if (reason !== undefined && Object.hasOwn(REASONS, reason)) return REASONS[reason]!();
  if (reason !== undefined && /^[A-Z]/.test(reason)) return m.whyOther({ reason });
  return share.state === "ended" ? m.whyEnded() : "";
}

export const isLive = (s: Pick<ResultShare, "state">): boolean => s.state === "copying" || s.state === "ready";

/** Whether the workspace lets people share results: every list page says it. */
export const sharingQuery = (ws: string) => ({
  queryKey: [...shareKeys.results(ws), "~enabled"] as const,
  queryFn: async () =>
    body(
      await api.GET("/api/v1/w/{ws}/result-shares", {
        params: { path: { ws }, query: { direction: "by_me" as const, page_size: 1 } },
      }),
    ).sharing_enabled,
});

/** One share, read again while its rows are copied. */
export const resultQuery = (ws: string, share: string) => ({
  queryKey: shareKeys.result(ws, share),
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/result-shares/{share}", { params: { path: { ws, share } } })),
  enabled: share !== "",
  refetchInterval: (q: { state: { data?: ResultShare } }) => (q.state.data?.state === "copying" ? POLL_MS : false),
});

/** The rows a reader has opened. Never read again by itself: each read is a record in the audit log. */
export const rowsQuery = (ws: string, share: string, enabled: boolean) => ({
  queryKey: shareKeys.resultRows(ws, share),
  queryFn: async ({ pageParam }: { pageParam: number }) =>
    body(
      await api.GET("/api/v1/w/{ws}/result-shares/{share}/rows", {
        params: { path: { ws, share }, query: { page: pageParam } },
      }),
    ),
  initialPageParam: 1,
  getNextPageParam: (last: { next_page_token?: string }) =>
    last.next_page_token === undefined ? undefined : Number(last.next_page_token),
  enabled,
  staleTime: Infinity,
  gcTime: 0,
  refetchOnWindowFocus: false,
  refetchOnReconnect: false,
  retry: false,
});
