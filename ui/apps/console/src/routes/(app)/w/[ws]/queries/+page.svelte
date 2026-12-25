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
  import {
    createInfiniteQuery,
    createMutation,
    createQuery,
    keepPreviousData,
    useQueryClient,
  } from "@tanstack/svelte-query";
  import Activity from "#lib/activity/Activity.svelte";
  import { badgeClass } from "#lib/computes/model.ts";
  import { computesQuery } from "#lib/computes/queries.ts";
  import * as m from "#lib/i18n/gen/queries.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import {
    dedupe,
    ended,
    rowKey,
    DEFAULT_FILTERS,
    filterSearch,
    firstLine,
    listText,
    parseFilters,
    showsFinished,
    showsLive,
    SOURCES,
    sourceText,
    sourceWord,
    startedText,
    STATES,
    stateView,
    summaryOf,
    TIMES,
    timeWord,
    zoneText,
    type FilterIds,
    type Filters,
    type QueryRecord,
    type QuerySummary,
  } from "#lib/queries/model.ts";
  import { cancelQuery, finishedQuery, liveQuery } from "#lib/queries/queries.ts";
  import { ApiError } from "#lib/api/client.ts";
  import { keys } from "#lib/query.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import { capabilitiesQuery, meQuery } from "#lib/session.ts";
  import { dataBytes, durationText } from "#lib/format.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import DataTable from "#lib/ui/DataTable.svelte";
  import type { TableColumn } from "#lib/ui/table.ts";

  const ws = $derived(page.params.ws ?? "");
  const caps = createQuery(() => capabilitiesQuery(ws));
  const canEveryone = $derived((caps.data?.monitor?.length ?? 0) > 0);
  const filters = $derived(parseFilters(page.url.searchParams, canEveryone));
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

  const nf = $derived(new Intl.NumberFormat(locale()));
  const loc = $derived(locale());

  function setFilter<K extends keyof Filters>(key: K, value: Filters[K]) {
    const next = { ...filters, [key]: value };
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(resolve("/(app)/w/[ws]/queries", { ws }) + filterSearch(next), { replace: true, reset: false });
  }

  function clearFilters() {
    void goto(resolve("/(app)/w/[ws]/queries", { ws }), { replace: true, reset: false });
  }

  const elapsed = (q: QuerySummary) => {
    const since = Date.parse(q.started_at ?? q.submitted_at ?? "");
    return Number.isFinite(since) ? durationText(Math.max(0, now - since), loc) : m.noValue();
  };
  const metaLine = (q: QuerySummary) =>
    m.liveMeta({ person: q.person, source: sourceText(q.source, q.source_name), compute: q.compute });

  let notice = $state<{ title: string; error?: unknown } | undefined>();
  const reason = (e: unknown) => (e instanceof Error ? e.message : String(e));

  // Cancel: only your own console statement's query (`cancel_by`), so at once, without a question.
  const cancel = createMutation(() => ({
    mutationFn: (q: QuerySummary) => cancelQuery(ws, q.cancel_by ?? ""),
    onMutate: () => (notice = undefined),
    onSuccess: (stopped: boolean) => {
      if (!stopped) notice = { title: m.cancelFinished() };
    },
    onError: (error: unknown) =>
      (notice =
        error instanceof ApiError && error.status === 409
          ? { title: m.cancelFinished() }
          : { title: m.cancelFailed({ reason: reason(error) }), error }),
    onSettled: () => client.invalidateQueries({ queryKey: keys.queryAll(ws) }),
  }));

  const again = createMutation(() => ({
    // Never a run from here: the record's text is masked, so the SQL editor opens it for the person to check.
    // Loaded on the click: it brings the editor's files and drafts along, which this list does not need (U5).
    mutationFn: async (q: QuerySummary) => {
      const { openAgain, encodePath } = await import("#lib/queries/again.ts");
      return encodePath(await openAgain(ws, q));
    },
    onMutate: () => (notice = undefined),
    onSuccess: (file: string) => goto(resolve("/(app)/w/[ws]/sql/[...file]", { ws, file })),
    onError: (error: unknown) => (notice = { title: m.runAgainFailed({ reason: reason(error) }), error }),
  }));

  // The lists wait on the capabilities and on `/me`: a failed read of either is the page's failed read.
  // An unserved capability report (404) is not a failure: the lists are read without it.
  const failedRead = $derived(caps.isError && !isNotServed(caps.error) ? caps : me.isError ? me : undefined);

  const columns: TableColumn<QuerySummary>[] = $derived([
    { id: "status", name: m.colStatus(), kind: "state", show: "always", cell: statusCell },
    { id: "query", name: m.colQuery(), kind: "lead", show: "always", cell: queryCell },
    { id: "source", name: m.colSource(), wide: true, text: (q) => sourceText(q.source, q.source_name) },
    { id: "compute", name: m.colCompute(), wide: true, text: (q) => q.compute },
    { id: "started", name: m.colStarted(), text: (q) => startedText(q.started_at ?? q.submitted_at ?? "", now, loc) },
    {
      id: "duration",
      name: m.colDuration(),
      kind: "num",
      text: (q) => (q.wall_ms == null ? undefined : durationText(q.wall_ms, loc)),
    },
    {
      id: "rows",
      name: m.colRows(),
      kind: "num",
      wide: true,
      text: (q) => (q.rows == null ? undefined : nf.format(q.rows)),
    },
    {
      id: "read",
      name: m.colRead(),
      kind: "num",
      wide: true,
      text: (q) => (q.bytes_read == null ? undefined : dataBytes(q.bytes_read, loc)),
    },
    ...(filters.person === "everyone"
      ? [{ id: "person", name: m.filterPerson(), text: (q: QuerySummary) => q.person }]
      : []),
  ]);
</script>

{#snippet statusCell(q: QuerySummary)}
  {@const view = stateView(q.state)}
  <span class={badgeClass(view.tone)}>{view.word}</span>
{/snippet}

{#snippet queryCell(q: QuerySummary)}
  <a class="k-row-link qy-text" href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id: q.id })}>
    {listText(q.text) || q.id}
  </a>
  {#if q.error_class}<code class="qy-error">{q.error_class}</code>{/if}
{/snippet}

{#snippet rowActs(q: QuerySummary)}
  {#if q.state === "cancelled" && q.mine}
    <button
      class="k-btn k-btn--sm"
      aria-label={m.runAgainName({ query: firstLine(q.text) })}
      disabled={again.isPending}
      onclick={() => again.mutate(q)}
    >
      {m.runAgain()}
    </button>
  {/if}
{/snippet}

<Activity {ws} tab="queries">
  <div class="q-filters" role="group" aria-label={m.filtersLabel()}>
    {#if canEveryone}
      <label class="c-filter">
        <span>{m.filterPerson()}</span>
        <select
          class="k-select"
          value={filters.person}
          onchange={(e) => setFilter("person", e.currentTarget.value === "everyone" ? "everyone" : "me")}
        >
          <option value="me">{m.personMe()}</option>
          <option value="everyone">{m.personEveryone()}</option>
        </select>
      </label>
    {/if}
    <label class="c-filter">
      <span>{m.filterStatus()}</span>
      <select
        class="k-select"
        value={filters.status}
        onchange={(e) => setFilter("status", STATES.find((s) => s === e.currentTarget.value) ?? "")}
      >
        <option value="">{m.any()}</option>
        {#each STATES as s (s)}<option value={s}>{stateView(s).word}</option>{/each}
      </select>
    </label>
    <label class="c-filter">
      <span>{m.filterCompute()}</span>
      <select class="k-select" value={filters.compute} onchange={(e) => setFilter("compute", e.currentTarget.value)}>
        <option value="">{m.any()}</option>
        {#each computeNames as c (c)}<option value={c}>{c}</option>{/each}
      </select>
    </label>
    <label class="c-filter">
      <span>{m.filterSource()}</span>
      <select
        class="k-select"
        value={filters.source}
        onchange={(e) => setFilter("source", SOURCES.find((s) => s === e.currentTarget.value) ?? "")}
      >
        <option value="">{m.any()}</option>
        {#each SOURCES as s (s)}<option value={s}>{sourceWord(s)}</option>{/each}
      </select>
    </label>
    <label class="c-filter">
      <span>{m.filterTime()}</span>
      <select
        class="k-select"
        value={filters.time}
        onchange={(e) => setFilter("time", TIMES.find((t) => t === e.currentTarget.value) ?? DEFAULT_FILTERS.time)}
      >
        {#each TIMES as t (t)}<option value={t}>{timeWord(t)}</option>{/each}
      </select>
    </label>
  </div>

  {#if notice}
    <ErrorState error={notice.error} title={notice.title} />
  {/if}

  {#if failedRead}
    <ErrorState read error={failedRead.error} onRetry={() => failedRead.refetch()} />
  {:else}
    {#if showsLive(filters)}
      <section class="qy-live" aria-labelledby="qy-live-title">
        <h2 id="qy-live-title">
          {m.liveTitle()}
          {#if live.isSuccess}<span class="k-badge">{nf.format(liveRows.length)}</span>{/if}
        </h2>
        {#if live.isError}
          <ErrorState read error={live.error} onRetry={() => live.refetch()} />
        {:else if !live.isSuccess}
          <Loading lines={2} />
        {:else if liveRows.length === 0}
          <p class="qy-quiet">{m.liveEmpty()}</p>
        {:else}
          <ul class="qy-live-list">
            {#each liveRows as q (q.key)}
              {@const view = stateView(q.state)}
              <li class="qy-live-row">
                <span class={badgeClass(view.tone)}>{view.word}</span>
                <div class="qy-live-main">
                  <a class="qy-text" href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id: q.id })}>
                    {listText(q.text) || q.id}
                  </a>
                  <span class="qy-meta">{metaLine(q)}</span>
                  {#if q.state === "running"}
                    <span class="qy-meta">{m.elapsedLine({ elapsed: elapsed(q) })}</span>
                  {:else}
                    <span class="qy-meta">{m.queuedLine()}</span>
                  {/if}
                </div>
                {#if q.cancel_by}
                  <button
                    class="k-btn k-btn--sm"
                    aria-label={m.cancelName({ query: firstLine(q.text) || q.id })}
                    disabled={cancel.isPending}
                    onclick={() => cancel.mutate(q)}
                  >
                    {m.cancel()}
                  </button>
                {/if}
              </li>
            {/each}
          </ul>
        {/if}
      </section>
    {/if}

    {#if showsFinished(filters)}
      <section class="qy-finished" aria-labelledby="qy-finished-title">
        <h2 id="qy-finished-title">{m.finishedTitle()}</h2>
        <DataTable
          label={m.listLabel()}
          id="activity-queries"
          key={(q: QuerySummary) => q.key}
          {columns}
          acts={rowActs}
          list={{
            rows: finishedRows,
            complete: false,
            loading: finished.isFetchingNextPage || finished.isPlaceholderData,
            error: finished.error ?? undefined,
            retry: () => void (finished.isFetchNextPageError ? finished.fetchNextPage() : finished.refetch()),
            more: finished.hasNextPage ? () => void finished.fetchNextPage() : undefined,
          }}
          clearFilters={filtered ? clearFilters : undefined}
        >
          {#snippet empty()}
            <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="hist" />
          {/snippet}
        </DataTable>
        {#if finishedRows?.length}<p class="qy-zone">{m.zoneLine({ zone: zoneText(now) })}</p>{/if}
      </section>
    {/if}
  {/if}
</Activity>
