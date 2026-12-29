<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Activity, Queries, `/w/{ws}/queries` (the served `GET …/queries`): the live
     block (running and queued; read every 5 s while visible), five filters that live in the address (person "me"
     first, "everyone" only with Monitor somewhere), and the ended list a page at a time with "Show more". A live
     query your console statement runs offers Cancel (at once: it is your own); someone else's has no cancel route
     yet. A cancelled query of yours offers Run again. -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import "#lib/queries/queries.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery, keepPreviousData, useQueryClient } from "@tanstack/svelte-query";
  import { computesQuery } from "#lib/computes/queries.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/queries.ts";
  import {
    dedupe,
    ended,
    rowKey,
    DEFAULT_FILTERS,
    filterSearch,
    parseFilters,
    showsFinished,
    showsLive,
    REPORTERS,
    SOURCES,
    sourceWord,
    STATES,
    stateView,
    summaryOf,
    TIMES,
    timeWord,
    type FilterIds,
    type Filters,
    type QueryRecord,
    type Notice,
  } from "#lib/queries/model.ts";
  import { finishedQuery, liveQuery } from "#lib/queries/queries.ts";
  import { keys } from "#lib/query.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import AreaHead from "#lib/frame/AreaHead.svelte";
  import { capabilitiesQuery, meQuery } from "#lib/session.ts";
  import { loadPart } from "#lib/nav.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import FilterRow from "#lib/ui/FilterRow.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  const ws = $derived(page.params.ws ?? "");
  const caps = createQuery(() => capabilitiesQuery(ws));
  const canEveryone = $derived((caps.data?.monitor?.length ?? 0) > 0);
  const filters = $derived(parseFilters(page.url.searchParams, canEveryone));
  const filtersSet = $derived(
    (Object.keys(DEFAULT_FILTERS) as (keyof Filters)[]).filter((k) => filters[k] !== DEFAULT_FILTERS[k]).length,
  );
  const computes = createQuery(() => computesQuery(ws));
  // The address's compute is an option from the first render, so the select shows it before the list loads.
  const computeNames = $derived(
    [...new Set([...(computes.data?.items ?? []).map((c) => c.name), filters.compute].filter(Boolean))].sort(),
  );
  const client = useQueryClient();
  const me = createQuery(() => meQuery());

  // The server filters by ids: "me" is the caller's principal id, the address's compute (a name) its id.
  const ids = $derived<FilterIds>({
    me: me.data?.id,
    compute: computes.data?.items.find((c) => c.name === filters.compute)?.id,
  });
  // The reads wait for the capabilities, so "everyone" in a shared address is not first read as "me", and for the
  // ids they send.
  const ready = $derived(
    (caps.isSuccess || isNotServed(caps.error)) && me.isSuccess && (!filters.compute || !computes.isPending),
  );
  const live = createQuery(() => liveQuery(ws, filters, ids, ready && showsLive(filters)));
  const finished = createInfiniteQuery(() => ({
    ...finishedQuery(ws, filters, ids, ready && showsFinished(filters)),
    placeholderData: keepPreviousData,
  }));
  const nameOf = $derived(new Map((computes.data?.items ?? []).map((c) => [c.id, c.name])));
  const row = (r: QueryRecord) => summaryOf(r, me.data?.id, (id) => nameOf.get(id));
  const liveRows = $derived(dedupe((live.data ?? []).map(row)));
  const finishedRows = $derived(finished.data && dedupe(finished.data.pages.flatMap((p) => p.items).map(row)));
  const filtered = $derived(filterSearch(filters) !== "");

  // Pages of live rows alone may come before the ended ones: read on until there is a row to show.
  $effect(() => {
    if (finishedRows?.length === 0 && finished.hasNextPage && !finished.isFetching && !finished.isError)
      void finished.fetchNextPage();
  });

  // A query that ends on its own leaves the live answer; read the finished list again so it shows there.
  let seenLive: { key: string; rows: Set<string> } | undefined;
  $effect(() => {
    const key = JSON.stringify([ws, filters]);
    const rows = new Set(liveRows.map(rowKey));
    if (!live.isSuccess) return;
    const before = seenLive?.key === key ? seenLive.rows : undefined;
    seenLive = { key, rows };
    if (before && ended(before, rows) && showsFinished(filters))
      void client.invalidateQueries({ queryKey: keys.queryList(ws, "finished", { f: filters, ids }) });
  });

  let now = $state(Date.now());
  $effect(() => {
    // Elapsed times tick each second while something runs; the zone line and "today" need no faster clock.
    const timer = setInterval(() => (now = Date.now()), liveRows.length > 0 ? 1_000 : 60_000);
    return () => clearInterval(timer);
  });

  function setFilter<K extends keyof Filters>(key: K, value: Filters[K]) {
    const next = { ...filters, [key]: value };
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(resolve("/(app)/w/[ws]/queries", { ws }) + filterSearch(next), { replace: true, reset: false });
  }

  function clearFilters() {
    void goto(resolve("/(app)/w/[ws]/queries", { ws }), { replace: true, reset: false });
  }

  let notice = $state<Notice | undefined>();
  // The lists' code is asked for with the page, beside the reads, so the first paint does not wait for it.
  const lists = () => import("#lib/queries/Lists.svelte");
  void loadPart(lists).catch(() => undefined);

  // The lists wait on the capabilities and on `/me`: a failed read of either is the page's failed read.
  // An unserved capability report (404) is not a failure: the lists are read without it.
  // A person's name leads to their page in Access when the viewer may open it.
  const people = $derived(isNotServed(caps.error) || (caps.data?.menu.includes("access") ?? false));
  const failedRead = $derived(caps.isError && !isNotServed(caps.error) ? caps : me.isError ? me : undefined);
</script>

<svelte:head><title>{m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <AreaHead
    {ws}
    entry="activity"
    current="queries"
    title={m.title()}
    help={`${canEveryone ? m.rules() : m.rulesOwn()} ${m.columnsHelp()}`}
  />

  <FilterRow label={m.filtersLabel()} set={filtersSet}>
    {#if canEveryone}
      <label class="k-filter">
        <span>{m.filterPerson()}</span>
        <span class="k-select-wrap">
          <select
            class="k-select"
            value={filters.person}
            disabled={filters.reported === "compute"}
            onchange={(e) => setFilter("person", e.currentTarget.value === "everyone" ? "everyone" : "me")}
          >
            <option value="me">{m.personMe()}</option>
            <option value="everyone">{m.personEveryone()}</option>
          </select>
          <Icon name="cd" small />
        </span>
      </label>
    {/if}
    <label class="k-filter">
      <span>{m.filterStatus()}</span>
      <span class="k-select-wrap">
        <select
          class="k-select"
          value={filters.status}
          onchange={(e) => setFilter("status", STATES.find((s) => s === e.currentTarget.value) ?? "")}
        >
          <option value="">{m.any()}</option>
          {#each STATES as s (s)}<option value={s}>{stateView(s).word}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    </label>
    <label class="k-filter">
      <span>{m.filterCompute()}</span>
      <span class="k-select-wrap">
        <select class="k-select" value={filters.compute} onchange={(e) => setFilter("compute", e.currentTarget.value)}>
          <option value="">{m.any()}</option>
          {#each computeNames as c (c)}<option value={c}>{c}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    </label>
    <label class="k-filter">
      <span>{m.filterSource()}</span>
      <span class="k-select-wrap">
        <select
          class="k-select"
          value={filters.source}
          onchange={(e) => setFilter("source", SOURCES.find((s) => s === e.currentTarget.value) ?? "")}
        >
          <option value="">{m.any()}</option>
          {#each SOURCES as s (s)}<option value={s}>{sourceWord(s)}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    </label>
    <label class="k-filter">
      <span>{m.filterReported()}</span>
      <span class="k-select-wrap">
        <select
          class="k-select"
          value={filters.reported}
          onchange={(e) => setFilter("reported", REPORTERS.find((r) => r === e.currentTarget.value) ?? "")}
        >
          <option value="">{m.any()}</option>
          {#each REPORTERS as r (r)}<option value={r}>
              {r === "platform" ? m.byPlatform() : m.byCompute()}
            </option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    </label>
    <label class="k-filter">
      <span>{m.filterTime()}</span>
      <span class="k-select-wrap">
        <select
          class="k-select"
          value={filters.time}
          onchange={(e) => setFilter("time", TIMES.find((t) => t === e.currentTarget.value) ?? DEFAULT_FILTERS.time)}
        >
          {#each TIMES as t (t)}<option value={t}>{timeWord(t)}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    </label>
  </FilterRow>

  {#if notice}
    <ErrorState error={notice.error} title={notice.title} />
  {/if}

  {#if failedRead}
    <ErrorState read error={failedRead.error} onRetry={() => failedRead.refetch()} />
  {:else}
    <Lazy load={lists} loading={Loading}>
      {#snippet children(Lists)}
        <Lists
          {ws}
          {filters}
          {liveRows}
          {finishedRows}
          {live}
          {finished}
          {now}
          {filtered}
          {people}
          {clearFilters}
          onfailed={(n) => (notice = n)}
        />
      {/snippet}
    </Lazy>
  {/if}
</div>
