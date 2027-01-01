// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// How a materialized view or a streaming table is kept up to date: its state, its updates and its use, as the
// platform last saw them.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import type { Tone } from "#lib/computes/model.ts";
import * as m from "#lib/i18n/gen/datasetupdates.ts";

export type DatasetState = components["schemas"]["DatasetState"];
export type DatasetUpdate = components["schemas"]["DatasetRefreshEntry"];
type DatasetUsage = components["schemas"]["DatasetUsage"];

export const datasetKey = (ws: string, name: string) => ["w", ws, "dataset", name] as const;

export const stateQuery = (ws: string, name: string) => ({
  queryKey: [...datasetKey(ws, name), "state"] as const,
  queryFn: async () =>
    body(await api.GET("/api/v1/w/{ws}/datasets/{full_name}/state", { params: { path: { ws, full_name: name } } })),
});

/** What the runs of the last 30 days did with it, newest first, a page at a time. */
export const updatesQuery = (ws: string, name: string) => ({
  queryKey: [...datasetKey(ws, name), "updates"] as const,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/datasets/{full_name}/refreshes", {
        params: {
          path: { ws, full_name: name },
          query: { page_size: 20, ...(pageParam ? { page_token: pageParam } : {}) },
        },
      }),
    ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token ?? undefined,
});

export const usageQuery = (ws: string, name: string) => ({
  queryKey: [...datasetKey(ws, name), "usage"] as const,
  queryFn: async () =>
    body(
      await api.GET("/api/v1/w/{ws}/datasets/{full_name}/usage", {
        params: { path: { ws, full_name: name }, query: { days: "30" } },
      }),
    ),
});

const STATES: Readonly<Record<string, { tone: Tone; text: () => string; note?: () => string }>> = {
  fresh: { tone: "ok", text: m.fresh },
  stale: { tone: "warn", text: m.stale },
  refreshing: { tone: "info", text: m.refreshing },
  failed: { tone: "err", text: m.failed },
  paused: { tone: "warn", text: m.paused, note: m.pausedNote },
  not_filled: { tone: "plain", text: m.notFilled },
  blocked_by_policy: { tone: "warn", text: m.blocked, note: m.blockedNote },
  loaded: { tone: "plain", text: m.loaded, note: m.loadedNote },
  unknown: { tone: "plain", text: m.unknown },
};

/** The state in words. One that this console does not know is shown as it is. */
export function stateText(state: string): { tone: Tone; text: string; note?: string } {
  const known = Object.hasOwn(STATES, state) ? STATES[state] : undefined;
  if (!known) return { tone: "plain", text: state };
  return { tone: known.tone, text: known.text(), ...(known.note && { note: known.note() }) };
}

/** Whether asking for an update now can do anything. */
export const canUpdate = (s: DatasetState): boolean => !["paused", "blocked_by_policy"].includes(s.state);

/** How often it was read, over the days that are known; nothing when no day is. */
export function readsOf(usage: DatasetUsage | undefined): { reads: number; known: number } | undefined {
  const days = (usage?.usage ?? []).flatMap((day) => (day.reads == null ? [] : [day.reads]));
  return days.length === 0 ? undefined : { reads: days.reduce((a, b) => a + b, 0), known: days.length };
}

/** How long the update worked; nothing while it does, or when the platform did not see it begin. */
export function workedMs(u: DatasetUpdate): number | undefined {
  const ms = Date.parse(u.ended_at ?? "") - Date.parse(u.started_at ?? "");
  return Number.isFinite(ms) && ms >= 0 ? ms : undefined;
}
