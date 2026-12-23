// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Home's data (served `GET …/home`): the caller's recent work, the default compute and the first steps. A recent
// query is known by its statement id alone, so the caller's own query list gives its text and its page's address.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import type { Tone } from "#lib/computes/state.ts";
import * as m from "#lib/i18n/gen/onboarding.ts";
import { listText, stateView, type QueryRecord } from "#lib/queries/model.ts";

export type HomeBody = components["schemas"]["HomeBody"];
export type RecentItem = components["schemas"]["RecentItem"];

/** The items of recent work Home shows; the Queries page has the rest. */
export const RECENT_SHOWN = 3;

export const homeQuery = (ws: string) => ({
  queryKey: ["w", ws, "home"],
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/home", { params: { path: { ws } } })),
  staleTime: 0,
});

/** The caller's newest queries, for the names of the recent ones. */
export const ownQueriesQuery = (ws: string, me: string | undefined, enabled: boolean) => ({
  // Under `query`, so a `query.state` event refreshes them (keys in query.ts).
  queryKey: ["w", ws, "query", "home", me ?? ""],
  queryFn: async () =>
    body(
      await api.GET("/api/v1/w/{ws}/queries", {
        params: { path: { ws }, query: { person: me ?? "", page_size: 50 } },
      }),
    ).items,
  enabled: enabled && me !== undefined,
  staleTime: 0,
});

/** A recent item as its row shows it. `query`: the id of its page, when the query list still knows it. */
export type RecentRow = { id: string; title: string; query?: string; word: string; tone: Tone; at: string };

const KIND: Record<RecentItem["kind"], () => string> = {
  query: m.homeKindQuery,
  notebook: m.homeKindNotebook,
  run: m.homeKindRun,
};

/** A statement's states, as the words the Queries page has for them. */
const AS_QUERY: Record<string, string> = { pending: "queued", succeeded: "finished" };

export function recentRow(item: RecentItem, queries: readonly QueryRecord[]): RecentRow {
  const record = item.kind === "query" ? queries.find((q) => q.statement_id === item.id) : undefined;
  const view =
    item.state === "not_started"
      ? ({ word: m.homeNotStarted(), tone: "plain" } as const)
      : stateView(AS_QUERY[item.state] ?? item.state);
  const kind = KIND[item.kind] as (() => string) | undefined;
  return {
    id: item.id,
    title: listText(record?.statement_text ?? "") || (kind?.() ?? item.kind),
    ...(record && { query: record.id }),
    ...view,
    at: item.at,
  };
}

/** Whether a first step is known to be done. The server does not see every way to do one, so no step is ever "to do". */
export const stepDone = (home: HomeBody | undefined, step: string): boolean =>
  home?.first_steps.steps.some((s) => s.step === step && s.at != null) ?? false;
