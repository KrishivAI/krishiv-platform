<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Queries, `/w/{ws}/queries` (wireframe queries.html; the served `GET …/queries`): the live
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
  import { createInfiniteQuery, createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { badgeClass } from "#lib/computes/model.ts";
  import { computesQuery } from "#lib/computes/queries.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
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
    REPORTERS,
    SOURCES,
    sourceText,
    sourceWord,
    startedText,
    STATES,
    stateView,
    summaryOf,
    TIMES,
    timeWord,
    windowWord,
    zoneText,
    type FilterIds,
    type Filters,
    type QueryRecord,
    type QuerySummary,
  } from "#lib/queries/model.ts";
  import { cancelQuery, finishedQuery, liveQuery, openAgain } from "#lib/queries/queries.ts";
  import { ApiError } from "#lib/api/client.ts";
  import { encodePath } from "#lib/sql/saved.ts";
  import { keys } from "#lib/query.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import { capabilitiesQuery, meQuery } from "#lib/session.ts";
  import { dataBytes, durationText } from "#lib/format.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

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
  const finished = createInfiniteQuery(() => finishedQuery(ws, filters, ids, ready && showsFinished(filters)));
  const nameOf = $derived(new Map((computes.data?.items ?? []).map((c) => [c.id, c.name])));
  const row = (r: QueryRecord) => summaryOf(r, me.data?.id, (id) => nameOf.get(id));
  const liveRows = $derived(dedupe((live.data ?? []).map(row)));
  const finishedRows = $derived(dedupe(finished.data?.pages.flatMap((p) => p.items).map(row) ?? []));
  const filtered = $derived(filterSearch(filters) !== "");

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
    void goto(resolve("/(app)/w/[ws]/queries", { ws }) + filterSearch(next), { replace: true });
  }

  function clearFilters() {
    void goto(resolve("/(app)/w/[ws]/queries", { ws }), { replace: true });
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
    mutationFn: (q: QuerySummary) => openAgain(ws, q),
    onMutate: () => (notice = undefined),
    onSuccess: (path: string) => goto(resolve("/(app)/w/[ws]/sql/[...file]", { ws, file: encodePath(path) })),
    onError: (error: unknown) => (notice = { title: m.runAgainFailed({ reason: reason(error) }), error }),
  }));

  // A failed capabilities or `/me` read is the page's failed read: the lists wait on both and would otherwise stay
  // pending.
  // An unserved capability report (404) is not a failure: the lists are read without it.
  const capsFailed = $derived(caps.isError && !isNotServed(caps.error));
  const pending = $derived(
    !capsFailed &&
      !me.isError &&
      ((showsLive(filters) && live.isPending) ||
        (showsFinished(filters) && finished.isPending) ||
        caps.isPending ||
        me.isPending),
  );
  const failedRead = $derived(
    (capsFailed ? caps : undefined) ??
      (me.isError ? me : undefined) ??
      (showsLive(filters) && live.isError ? live : undefined) ??
      (finished.isError ? finished : undefined),
  );
</script>

{#snippet more()}
  {#if finished.hasNextPage}
    <button class="k-btn k-btn--sm" disabled={finished.isFetchingNextPage} onclick={() => finished.fetchNextPage()}>
      {m.showMore()}
    </button>
  {/if}
{/snippet}

<svelte:head><title>{m.title()} · {ws} · {frame.productName()}</title></svelte:head>
<div class="k-page">
  <div class="k-page-head">
    <div>
      <h1>{m.title()}</h1>
      <p class="sub">{canEveryone ? m.introMonitor({ ws }) : m.introOwn({ ws })}</p>
    </div>
  </div>

  <div class="q-filters" role="group" aria-label={m.filtersLabel()}>
    {#if canEveryone}
      <label class="c-filter">
        <span>{m.filterPerson()}</span>
        <select
          class="k-select"
          value={filters.person}
          disabled={filters.reported === "compute"}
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
      <span>{m.filterReported()}</span>
      <select
        class="k-select"
        value={filters.reported}
        onchange={(e) => setFilter("reported", REPORTERS.find((r) => r === e.currentTarget.value) ?? "")}
      >
        <option value="">{m.any()}</option>
        {#each REPORTERS as r (r)}<option value={r}>{r === "platform" ? m.byPlatform() : m.byCompute()}</option>{/each}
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

  {#if pending}
    <Loading lines={5} />
  {:else if failedRead}
    <ErrorState read error={failedRead.error} onRetry={() => failedRead.refetch()} />
  {:else}
    {#if showsLive(filters)}
      <section class="qy-live" aria-labelledby="qy-live-title">
        <h2 id="qy-live-title">
          {m.liveTitle()} <span class="k-badge">{nf.format(liveRows.length)}</span>
        </h2>
        {#if liveRows.length === 0}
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
                  {#if q.reported}<span class="k-badge k-badge--nodot">{m.reportedMark()}</span>{/if}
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
      <section aria-labelledby="qy-finished-title">
        <h2 id="qy-finished-title">{m.finishedTitle()}</h2>
        {#if finishedRows.length === 0}
          <!-- Pages of live rows alone may come before the ended ones: "Show more" reads on even with none shown. -->
          {#if filtered}
            <Empty title={m.noMatchTitle()} body={m.noMatchBody()} icon="search">
              {#snippet actions()}
                <button class="k-btn" onclick={clearFilters}>{m.clearFilters()}</button>
                {@render more()}
              {/snippet}
            </Empty>
          {:else if finished.hasNextPage}
            <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="hist">
              {#snippet actions()}{@render more()}{/snippet}
            </Empty>
          {:else}
            <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="hist" />
          {/if}
        {:else}
          <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
          <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listLabel()}>
            <table class="k-grid k-grid--cards qy-list">
              <thead>
                <tr>
                  <th>{m.colStatus()}</th>
                  <th>{m.colQuery()}</th>
                  <th class="c-opt">{m.colSource()}</th>
                  <th class="c-opt">{m.colCompute()}</th>
                  <th>{m.colStarted()}</th>
                  <th class="num">{m.colDuration()}</th>
                  <th class="num c-opt2">{m.colRows()}</th>
                  <th class="num c-opt2">{m.colRead()}</th>
                  <th><span class="sr-only">{m.colActions()}</span></th>
                </tr>
              </thead>
              <tbody>
                {#each finishedRows as q (q.key)}
                  {@const view = stateView(q.state)}
                  <tr>
                    <td data-label={m.colStatus()}><span class={badgeClass(view.tone)}>{view.word}</span></td>
                    <td class="lead qy-cell-text" data-label={m.colQuery()}>
                      <a class="qy-text" href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id: q.id })}>
                        {listText(q.text) || q.id}
                      </a>
                      {#if q.reported}<span class="k-badge k-badge--nodot">{m.reportedMark()}</span>{/if}
                      {#if q.error_class}<code class="qy-error">{q.error_class}</code>{/if}
                    </td>
                    <td class="c-opt" data-label={m.colSource()}>{sourceText(q.source, q.source_name)}</td>
                    <td class="c-opt" data-label={m.colCompute()}>{q.compute}</td>
                    <td data-label={m.colStarted()}>{startedText(q.started_at ?? q.submitted_at ?? "", now, loc)}</td>
                    <td class="num" data-label={m.colDuration()}>
                      {q.wall_ms == null ? m.noValue() : durationText(q.wall_ms, loc)}
                    </td>
                    <td class="num c-opt2" data-label={m.colRows()}>
                      {q.rows == null ? m.noValue() : nf.format(q.rows)}
                    </td>
                    <td class="num c-opt2" data-label={m.colRead()}>
                      {q.bytes_read == null ? m.noValue() : dataBytes(q.bytes_read, loc)}
                    </td>
                    <td data-label={m.colActions()}>
                      {#if q.state === "cancelled" && q.mine && !q.text_hidden}
                        <button
                          class="k-btn k-btn--sm"
                          aria-label={m.runAgainName({ query: firstLine(q.text) })}
                          disabled={again.isPending}
                          onclick={() => again.mutate(q)}
                        >
                          {m.runAgain()}
                        </button>
                      {/if}
                    </td>
                  </tr>
                {/each}
              </tbody>
            </table>
            <div class="k-grid-foot">
              <span>
                {m.shownLine({ shown: nf.format(finishedRows.length), window: windowWord(filters.time) })}
              </span>
              {@render more()}
              <span class="qy-zone">{m.zoneLine({ zone: zoneText(now) })}</span>
            </div>
          </div>
        {/if}
      </section>
    {/if}
  {/if}
</div>
