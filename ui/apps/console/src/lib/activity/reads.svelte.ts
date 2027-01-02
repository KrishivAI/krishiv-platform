// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The reads of Activity: one for each kind of row, each only where the open tab lists that kind. What goes on now is
// read again every few seconds; requests and proposals when one changes.
import {
  createInfiniteQuery,
  createQueries,
  createQuery,
  keepPreviousData,
  useQueryClient,
} from "@tanstack/svelte-query";
import { ApiError } from "#lib/api/client.ts";
import { getLive } from "#lib/api/live.svelte.ts";
import { alertsQuery } from "#lib/alerts/queries.ts";
import { objectQuery } from "#lib/catalog/queries.ts";
import { PROPOSAL_EVENTS, proposalsQuery } from "#lib/approvals/queries.ts";
import { computesQuery } from "#lib/computes/queries.ts";
import { isNotServed } from "#lib/frame/absence.ts";
import * as m from "#lib/i18n/gen/activity.ts";
import { locale } from "#lib/i18n/runtime.svelte.ts";
import { runStateView, type Run } from "#lib/jobs/model.ts";
import { LIVE_POLL_MS } from "#lib/queries/live.ts";
import {
  dedupe,
  ended,
  rowKey as queryKey,
  showsFinished,
  showsLive,
  summaryOf,
  type FilterIds,
  type QueryRecord,
} from "#lib/queries/model.ts";
import { finishedQuery, liveQuery } from "#lib/queries/queries.ts";
import { keys } from "#lib/query.ts";
import { REQUEST_EVENTS, requestsQuery } from "#lib/requests/queries.ts";
import { capabilitiesQuery, meQuery } from "#lib/session.ts";
import {
  alertRow,
  horizon,
  proposalRow,
  queryRow,
  queuedFrom,
  requestRow,
  rowKey,
  runRow,
  runsOf,
  type Source,
} from "./rows.ts";
import { goingRunsQuery, runsQuery } from "./runs-query.ts";
import { eventsQuery, firedFrom, ofTable, tableRow, tablesOf } from "./table-alerts.ts";
import type { ActivityTab, Asked } from "./tabs.ts";

/** How often the alerts, the findings on tables, and the runs while none goes on are read again. */
const QUIET_POLL_MS = 30_000;
/** More runs in progress than this take several answers to read, so they are read less often. */
const MANY_RUNS = 1000;
/** Pages read without being asked where the ones before hold no row to show, or are in no order of time. */
const PAGES_ALONE = 5;

export type Failed = { id: string; title: string; error: unknown; retry: () => unknown };

interface Pages {
  readonly data: { pages: readonly { items: readonly unknown[] }[] } | undefined;
  readonly hasNextPage: boolean;
  readonly isFetching: boolean;
  readonly isError: boolean;
  fetchNextPage: () => unknown;
}

/** `kinds`: the tabs whose rows are listed; `now`: the clock of the page. */
export function activityReads(
  of: () => { ws: string; tab: ActivityTab; kinds: readonly ActivityTab[]; asked: Asked; now: number },
) {
  const client = useQueryClient();
  const o = $derived(of());
  const has = (kind: ActivityTab) => o.kinds.includes(kind);

  const caps = createQuery(() => ({ ...capabilitiesQuery(o.ws), retryOnMount: false }));
  const me = createQuery(() => meQuery());
  const computes = createQuery(() => ({ ...computesQuery(o.ws), enabled: has("queries") }));
  const known = $derived((caps.isSuccess || isNotServed(caps.error)) && me.isSuccess);

  // The server filters by ids: "me" is the caller's principal id, the address's compute (a name) its id.
  const filters = $derived(o.asked.queries);
  const ids = $derived<FilterIds>({
    me: me.data?.id,
    compute: computes.data?.items.find((c) => c.name === filters.compute)?.id,
  });
  const ready = $derived(known && has("queries") && (!filters.compute || !computes.isPending));
  const live = createQuery(() => liveQuery(o.ws, filters, ids, ready && showsLive(filters)));
  const finished = createInfiniteQuery(() => ({
    ...finishedQuery(o.ws, filters, ids, ready && showsFinished(filters)),
    placeholderData: keepPreviousData,
  }));
  const runs = createInfiniteQuery(() => ({
    ...runsQuery(o.ws, o.asked.run),
    enabled: has("runs"),
    placeholderData: keepPreviousData,
    refetchInterval: (q: { state: { data?: { pages: { items: Run[] }[] } } }) =>
      q.state.data?.pages.some((p) => p.items.some((r) => runStateView(r.state).busy)) ? LIVE_POLL_MS : QUIET_POLL_MS,
  }));
  // Needed only where one page does not hold every run. It goes on once the last page is read: a run it found may be
  // in none of them yet.
  const aside = $derived(has("runs") && !o.asked.run.state && (runs.hasNextPage || (runs.data?.pages.length ?? 0) > 1));
  const goingRuns = createQuery(() => ({
    ...goingRunsQuery(o.ws, o.asked.run),
    enabled: aside,
    staleTime: 0,
    refetchInterval: (q: { state: { data?: Run[] } }) =>
      (q.state.data?.length ?? 0) > MANY_RUNS ? QUIET_POLL_MS : LIVE_POLL_MS,
  }));
  const alerts = createInfiniteQuery(() => ({
    ...alertsQuery(o.ws, o.asked.mine),
    enabled: has("alerts"),
    refetchInterval: QUIET_POLL_MS,
  }));
  // Krishiv's own findings on tables are nobody's: "Only mine" leaves them out.
  const findsTables = $derived(has("alerts") && !o.asked.mine);
  const events = createInfiniteQuery(() => ({
    ...eventsQuery(o.ws),
    enabled: findsTables,
    refetchInterval: QUIET_POLL_MS,
  }));
  const fired = $derived(findsTables ? (events.data?.pages ?? []).flatMap((p) => p.items) : []);
  const found = $derived(fired.filter(ofTable));
  // Read again too: a table can get another name, or go, while the page is open.
  const tables = createQueries(() => ({
    queries: tablesOf(found).map((id) => ({ ...objectQuery(o.ws, id), refetchInterval: QUIET_POLL_MS })),
  }));
  /** The table as it was last read. One that is gone keeps its old answer beside the error, and is not used. */
  const tableOf = (id: string | null | undefined) =>
    tables.find((t) => t.data?.id === id && !(t.error instanceof ApiError && t.error.status === 404))?.data;
  const requests = createInfiniteQuery(() => ({ ...requestsQuery(o.ws), enabled: known && has("requests") }));
  const asksChanges = $derived(has("requests") && (caps.data?.menu.includes("approvals") ?? isNotServed(caps.error)));
  const proposals = createInfiniteQuery(() => ({ ...proposalsQuery(o.ws), enabled: known && asksChanges }));

  $effect(() => (has("requests") ? getLive()?.watch(REQUEST_EVENTS) : undefined));
  $effect(() => (asksChanges ? getLive()?.watch(PROPOSAL_EVENTS) : undefined));

  // eslint-disable-next-line svelte/prefer-svelte-reactivity -- made anew each time, never changed
  const nameOf = $derived(new Map((computes.data?.items ?? []).map((c) => [c.id, c.name])));
  const summary = (r: QueryRecord) => summaryOf(r, me.data?.id, (id) => nameOf.get(id));
  const liveQueries = $derived(ready && showsLive(filters) ? dedupe((live.data ?? []).map(summary)) : []);
  const endedQueries = $derived(
    ready && showsFinished(filters) ? dedupe((finished.data?.pages ?? []).flatMap((p) => p.items).map(summary)) : [],
  );
  // eslint-disable-next-line svelte/prefer-svelte-reactivity -- made anew each time, never changed
  const going = $derived(new Set(liveQueries.map(queryKey)));

  const all = <T>(on: boolean, list: { data?: { pages: { items: T[] }[] } | undefined }): T[] =>
    on ? (list.data?.pages ?? []).flatMap((p) => p.items) : [];
  const pagedRuns = $derived(all(has("runs"), runs));
  const runsNow = $derived(aside ? (goingRuns.data ?? []) : []);
  const allRuns = $derived(
    goingRuns.dataUpdatedAt > runs.dataUpdatedAt ? runsOf(pagedRuns, runsNow) : runsOf(runsNow, pagedRuns),
  );
  // A read that failed holds nothing back: what it lacks is said above the list, with a button to read it again.
  const sources = $derived<Record<string, Source>>({
    queries: {
      // A query that ended between the two reads is in both: the newer read, of those that run, still has it.
      rows: [...liveQueries, ...endedQueries.filter((q) => !going.has(q.key))].map((q) => queryRow(q, locale())),
      more: endedQueries.length > 0 && finished.hasNextPage && !finished.isError,
    },
    runs: {
      rows: allRuns.map((r) => runRow(r, locale())),
      more: has("runs") && runs.hasNextPage && !runs.isError,
      to: queuedFrom(pagedRuns),
    },
    // In no order of time: they are read to their end, or as far as the page goes by itself.
    alerts: {
      rows: all(has("alerts"), alerts)
        .map((a) => alertRow(a, locale()))
        .filter((r) => o.tab === "alerts" || !r.quiet),
      more: false,
    },
    tables: {
      rows: found.map((e) => tableRow(e, tableOf(e.subject_id), o.ws, locale())),
      more: findsTables && events.hasNextPage && !events.isError,
      to: firedFrom(fired),
    },
    requests: {
      rows: all(has("requests"), requests).map((r) => requestRow(r, me.data?.id)),
      more: has("requests") && requests.hasNextPage && !requests.isError,
    },
    proposals: {
      rows: all(asksChanges, proposals).map((p) => proposalRow(p, o.now)),
      more: asksChanges && proposals.hasNextPage && !proposals.isError,
    },
  });
  const from = $derived(horizon(Object.values(sources)));
  // A page read again can hold a row twice while the list moves.
  const rows = $derived([
    // eslint-disable-next-line svelte/prefer-svelte-reactivity -- made anew each time, never changed
    ...new Map(
      Object.values(sources)
        .flatMap((s) => s.rows)
        .map((r) => [rowKey(r), r]),
    ).values(),
  ]);

  const readOn = (on: boolean, list: Pages, alone: boolean) => {
    const pages = list.data?.pages.length ?? 0;
    if (on && alone && pages > 0 && pages < PAGES_ALONE && list.hasNextPage && !list.isFetching && !list.isError)
      void list.fetchNextPage();
  };
  $effect(() => readOn(ready, finished, endedQueries.length === 0));
  $effect(() => readOn(has("alerts"), alerts, true));
  $effect(() => readOn(findsTables, events, found.length === 0));
  $effect(() => readOn(asksChanges, proposals, sources.proposals?.rows.length === 0));

  // A query that ends on its own leaves the live answer; read the ended ones again so it shows there.
  let seen: { key: string; rows: Set<string> } | undefined;
  $effect(() => {
    if (!live.isSuccess || !ready) return;
    const key = JSON.stringify([o.ws, filters]);
    const before = seen?.key === key ? seen.rows : undefined;
    seen = { key, rows: going };
    if (before && ended(before, going) && showsFinished(filters))
      void client.invalidateQueries({ queryKey: keys.queryList(o.ws, "finished", { f: filters, ids }) });
  });

  // The same for a run: the pages may have been read before it was queued, and then hold it in no state.
  let seenRuns: { key: string; rows: Set<string> } | undefined;
  let stale = $state(false);
  $effect(() => {
    if (!aside || !goingRuns.data) return void (seenRuns = undefined);
    const key = JSON.stringify([o.ws, o.asked.run]);
    // eslint-disable-next-line svelte/prefer-svelte-reactivity -- made anew each time, never changed
    const rows = new Set(goingRuns.data.map((r) => r.id));
    const before = seenRuns?.key === key ? seenRuns.rows : undefined;
    seenRuns = { key, rows };
    if (before && ended(before, rows)) stale = true;
  });
  // After what is being read, never in its place: that would throw away the page "Show more" asked for, and with runs
  // that end often a slow read would never be done. Nor while the page shows that "Show more" failed: it would take the
  // error and its button away. On a tab without runs it waits until they are listed again.
  $effect(() => {
    if (!stale || !has("runs") || runs.isFetching || runs.isFetchNextPageError) return;
    stale = false;
    void runs.refetch({ cancelRefetch: false });
  });

  const lists = $derived([
    { id: "queries", on: ready && showsFinished(filters), list: finished, title: m.queriesFailed },
    { id: "runs", on: has("runs"), list: runs, title: m.runsFailed },
    { id: "alerts", on: has("alerts"), list: alerts, title: m.alertsFailed },
    { id: "tables", on: findsTables, list: events, title: m.tablesFailed },
    { id: "requests", on: known && has("requests"), list: requests, title: m.requestsFailed },
    { id: "proposals", on: known && asksChanges, list: proposals, title: m.proposalsFailed },
  ]);
  const failed = $derived<Failed[]>([
    ...lists.flatMap(({ id, on, list, title }) =>
      on && list.isError
        ? [
            {
              id,
              title: title(),
              error: list.error,
              retry: () => (list.isFetchNextPageError ? list.fetchNextPage() : list.refetch()),
            },
          ]
        : [],
    ),
    ...(ready && live.isError && !finished.isError
      ? [{ id: "live", title: m.queriesFailed(), error: live.error, retry: () => live.refetch() }]
      : []),
    ...(aside && goingRuns.isError && !runs.isError
      ? [{ id: "going", title: m.runsFailed(), error: goingRuns.error, retry: () => goingRuns.refetch() }]
      : []),
  ]);
  /** Nothing is read without these two: the whole page fails with them. */
  const blocked = $derived(caps.isError && !isNotServed(caps.error) ? caps : me.isError ? me : undefined);

  return {
    get rows() {
      return rows;
    },
    /** How far back every kind is read; older rows wait for it. */
    get from() {
      return from;
    },
    get pending() {
      return (
        !known ||
        (has("queries") && !ready) ||
        (ready && showsLive(filters) && live.isPending) ||
        lists.some((l) => l.on && l.list.isPending)
      );
    },
    get failed() {
      return failed;
    },
    get blocked() {
      return blocked;
    },
    /** There are older rows, and whether they are being read. */
    get more() {
      return lists.some((l) => l.on && l.list.hasNextPage && !l.list.isError);
    },
    get reading() {
      return lists.some((l) => l.on && l.list.isFetchingNextPage);
    },
    /** The server stopped looking before the end of the requests, and gives no next page. */
    get truncated() {
      return has("requests") && requests.data?.pages.at(-1)?.truncated === true;
    },
    /** Reads on where the page ends: the kinds whose last row is the newest of the last ones. */
    older() {
      for (const { id, on, list } of lists) {
        const own = sources[id];
        if (
          on &&
          list.hasNextPage &&
          !list.isError &&
          !list.isFetchingNextPage &&
          (!own?.more || horizon([own]) >= from)
        ) {
          // The next page takes the place of a read of them all, which is then still to be done.
          if (id === "runs" && list.isFetching) stale = true;
          void list.fetchNextPage();
        }
      }
    },
  };
}
