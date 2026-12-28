<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The queries of one compute, a tab of its page: the lists of the Queries page (running and queued first, then the
     ended ones a page at a time) read for this compute, everyone's where the caller may see them. The filters stay on
     the Queries page, one link away with this compute chosen. -->
<script lang="ts">
  import "#lib/queries/queries.css";
  import { resolve } from "$app/paths";
  import { createInfiniteQuery, createQuery, keepPreviousData, useQueryClient } from "@tanstack/svelte-query";
  import { isNotServed } from "#lib/frame/absence.ts";
  import * as m from "#lib/i18n/gen/computes.ts";
  import {
    dedupe,
    DEFAULT_FILTERS,
    ended,
    filterSearch,
    rowKey,
    summaryOf,
    type FilterIds,
    type Filters,
    type Notice,
    type QueryRecord,
  } from "#lib/queries/model.ts";
  import Lists from "#lib/queries/Lists.svelte";
  import { finishedQuery, liveQuery } from "#lib/queries/queries.ts";
  import { keys } from "#lib/query.ts";
  import { capabilitiesQuery, meQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";

  let { ws, compute }: { ws: string; compute: { id: string; name: string } } = $props();

  const client = useQueryClient();
  const caps = createQuery(() => capabilitiesQuery(ws));
  const me = createQuery(() => meQuery());
  const filters = $derived<Filters>({
    ...DEFAULT_FILTERS,
    person: (caps.data?.monitor?.length ?? 0) > 0 ? "everyone" : "me",
    compute: compute.name,
  });
  const ids = $derived<FilterIds>({ me: me.data?.id, compute: compute.id });
  // An unserved capability report (404) is not a failure: the lists are read without it.
  const capsFailed = $derived(caps.isError && !isNotServed(caps.error));
  const ready = $derived((caps.isSuccess || isNotServed(caps.error)) && me.isSuccess);
  const live = createQuery(() => liveQuery(ws, filters, ids, ready));
  const finished = createInfiniteQuery(() => ({
    ...finishedQuery(ws, filters, ids, ready),
    placeholderData: keepPreviousData,
  }));
  const row = (r: QueryRecord) => summaryOf(r, me.data?.id, (id) => (id === compute.id ? compute.name : undefined));
  const liveRows = $derived(dedupe((live.data ?? []).map(row)));
  const finishedRows = $derived(finished.data && dedupe(finished.data.pages.flatMap((p) => p.items).map(row)));

  // Pages of live rows alone may come before the ended ones: read on until there is a row to show.
  $effect(() => {
    if (finishedRows?.length === 0 && finished.hasNextPage && !finished.isFetching && !finished.isError)
      void finished.fetchNextPage();
  });

  // A query that ends on its own leaves the live answer; read the ended list again so it shows there.
  let seenLive: { key: string; rows: Set<string> } | undefined;
  $effect(() => {
    const key = JSON.stringify([ws, filters]);
    const rows = new Set(liveRows.map(rowKey));
    if (!live.isSuccess) return;
    const before = seenLive?.key === key ? seenLive.rows : undefined;
    seenLive = { key, rows };
    if (before && ended(before, rows))
      void client.invalidateQueries({ queryKey: keys.queryList(ws, "finished", { f: filters, ids }) });
  });

  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), liveRows.length > 0 ? 1_000 : 60_000);
    return () => clearInterval(timer);
  });

  let notice = $state<Notice | undefined>();
  // The lists wait on the capabilities and on `/me`; each list shows its own failed read.
  const failedRead = $derived(capsFailed ? caps : me.isError ? me : undefined);
</script>

{#if notice}
  <ErrorState error={notice.error} title={notice.title} />
{/if}
{#if failedRead}
  <ErrorState read error={failedRead.error} onRetry={() => failedRead.refetch()} />
{:else}
  <Lists
    {ws}
    {filters}
    {liveRows}
    {finishedRows}
    {live}
    {finished}
    {now}
    filtered={false}
    clearFilters={() => undefined}
    onfailed={(n) => (notice = n)}
  />
{/if}
<p>
  <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved, with its own query string -->
  <a href={resolve("/(app)/w/[ws]/queries", { ws }) + filterSearch(filters)}>{m.queriesAll()}</a>
</p>
