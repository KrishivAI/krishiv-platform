<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The two lists of the Queries page: what runs or waits now, with Cancel on your own, and what ended, with Run again
     on a cancelled one of yours. The page reads them and keeps the filters. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { badgeClass } from "#lib/computes/model.ts";
  import { dataBytes, durationText } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/queries.ts";
  import * as lm from "#lib/i18n/gen/queries-list.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { loadPart } from "#lib/nav.ts";
  import { keys } from "#lib/query.ts";
  import {
    showsFinished,
    showsLive,
    stateView,
    type Filters,
    type Notice,
    type QuerySummary,
  } from "#lib/queries/model.ts";
  import { startedText } from "#lib/queries/live.ts";
  import { ranInSearch } from "#lib/queries/record.ts";
  import { firstLine, listText, sourceText, zoneText } from "#lib/queries/words.ts";
  import { NewRows } from "#lib/queries/waiting.svelte.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import DataTable from "#lib/ui/DataTable.svelte";
  import type { TableColumn } from "#lib/ui/table.ts";

  type Row = QuerySummary & { key: string };
  let {
    ws,
    filters,
    liveRows,
    finishedRows,
    live,
    finished,
    now,
    filtered,
    people = false,
    clearFilters,
    onfailed,
  }: {
    ws: string;
    filters: Filters;
    liveRows: Row[];
    /** Nothing until the first page is read. */
    finishedRows: Row[] | undefined;
    live: { isSuccess: boolean; isError: boolean; error: unknown; refetch: () => unknown };
    finished: {
      hasNextPage: boolean;
      isFetchingNextPage: boolean;
      isPlaceholderData: boolean;
      isFetchNextPageError: boolean;
      error: unknown;
      fetchNextPage: () => unknown;
      refetch: () => unknown;
    };
    now: number;
    filtered: boolean;
    /** The viewer may open Access: a person's name leads to their page there. */
    people?: boolean;
    clearFilters: () => void;
    /** What an action could not do, for the page's notice; `undefined` when a new one starts. */
    onfailed: (notice: Notice | undefined) => void;
  } = $props();

  const client = useQueryClient();
  const nf = $derived(new Intl.NumberFormat(locale()));
  const loc = $derived(locale());

  const list = $derived(JSON.stringify([ws, filters]));
  const liveList = new NewRows<Row>(() => ({ list, rows: liveRows, current: live.isSuccess }));
  const finishedList = new NewRows<Row>(() => ({
    list,
    rows: finishedRows ?? [],
    current: finishedRows !== undefined && !finished.isPlaceholderData,
  }));
  let liveHead = $state<HTMLElement>();
  let finishedHead = $state<HTMLElement>();
  /** The button leaves with its rows, so the focus goes to the list's heading. */
  function showNew(of: NewRows<Row>, head: HTMLElement | undefined) {
    of.show(of.waiting);
    head?.focus();
  }

  const elapsed = (q: QuerySummary) => {
    const since = Date.parse(q.started_at ?? q.submitted_at ?? "");
    return Number.isFinite(since) ? durationText(Math.max(0, now - since), loc) : m.noValue();
  };
  const metaLine = (q: QuerySummary) =>
    lm.liveMeta({ person: q.person, source: sourceText(q.source, q.source_name), compute: q.compute });

  const reason = (e: unknown) => (e instanceof Error ? e.message : String(e));

  // Cancel: only your own console statement's query (`cancel_by`), so at once, without a question.
  const cancel = createMutation(() => ({
    mutationFn: async (q: QuerySummary) => {
      const { cancelQuery } = await loadPart(() => import("#lib/queries/again.ts"));
      return cancelQuery(ws, q.cancel_by ?? "");
    },
    onMutate: () => onfailed(undefined),
    onSuccess: (stopped: boolean, q: QuerySummary) => {
      // The person's own action moves it to the finished list, so it does not wait there.
      finishedList.show([q]);
      if (!stopped) onfailed({ title: lm.cancelFinished() });
    },
    onError: (error: unknown) =>
      onfailed(
        error instanceof ApiError && error.status === 409
          ? { title: lm.cancelFinished() }
          : { title: lm.cancelFailed({ reason: reason(error) }), error },
      ),
    onSettled: () => client.invalidateQueries({ queryKey: keys.queryAll(ws) }),
  }));

  const again = createMutation(() => ({
    // Never a run from here: the record's text is masked, so the SQL editor opens it for the person to check.
    // Loaded on the click: it brings the editor's files and drafts along, which these lists do not need (U5).
    mutationFn: async (q: QuerySummary) => {
      const { openAgain, encodePath } = await loadPart(() => import("#lib/queries/again.ts"));
      return encodePath(await openAgain(ws, q));
    },
    onMutate: () => onfailed(undefined),
    onSuccess: (file: string) => goto(resolve("/(app)/w/[ws]/sql/[...file]", { ws, file })),
    onError: (error: unknown) => onfailed({ title: lm.runAgainFailed({ reason: reason(error) }), error }),
  }));

  const columns: TableColumn<QuerySummary>[] = $derived([
    { id: "status", name: lm.colStatus(), kind: "state", show: "always", cell: statusCell },
    { id: "query", name: lm.colQuery(), kind: "lead", show: "always", cell: queryCell },
    { id: "source", name: lm.colSource(), wide: true, text: (q) => sourceText(q.source, q.source_name) },
    { id: "compute", name: lm.colCompute(), wide: true, text: (q) => q.compute },
    { id: "started", name: lm.colStarted(), text: (q) => startedText(q.started_at ?? q.submitted_at ?? "", now, loc) },
    {
      id: "duration",
      name: lm.colDuration(),
      kind: "num",
      text: (q) => (q.wall_ms == null ? undefined : durationText(q.wall_ms, loc)),
    },
    {
      id: "rows",
      name: lm.colRows(),
      kind: "num",
      wide: true,
      text: (q) => (q.rows == null ? undefined : nf.format(q.rows)),
    },
    {
      id: "read",
      name: lm.colRead(),
      kind: "num",
      wide: true,
      text: (q) => (q.bytes_read == null ? undefined : dataBytes(q.bytes_read, loc)),
    },
    ...(filters.person === "everyone" ? [{ id: "person", name: m.filterPerson(), cell: personCell }] : []),
  ]);
</script>

{#snippet statusCell(q: QuerySummary)}
  {@const view = stateView(q.state)}
  <span class={badgeClass(view.tone)}>{view.word}</span>
{/snippet}

{#snippet tagLine(tag: string | null | undefined)}
  {#if tag}<span class="qy-meta qy-tag">{m.taggedAs({ tag })}</span>{/if}
{/snippet}

{#snippet queryCell(q: QuerySummary)}
  <!-- eslint-disable svelte/no-navigation-without-resolve -- a resolved path with a query string -->
  <a
    class="k-row-link qy-text"
    href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id: q.id }) +
      ranInSearch({ compute: q.compute_id, session: q.session })}
  >
    {listText(q.text) || q.id}
  </a>
  <!-- eslint-enable svelte/no-navigation-without-resolve -->
  {@render tagLine(q.query_tag)}
  {#if q.reported}<span class="k-badge k-badge--nodot">{m.reportedMark()}</span>{/if}
  {#if q.error_class}<code class="qy-error">{q.error_class}</code>{/if}
{/snippet}

{#snippet personCell(q: QuerySummary)}
  {#if people && q.person_id}
    <a href={resolve("/(app)/w/[ws]/access/[principal]", { ws, principal: q.person_id })}>{q.person}</a>
  {:else}{q.person || m.noValue()}{/if}
{/snippet}

{#snippet rowActs(q: QuerySummary)}
  {#if q.state === "cancelled" && q.mine && !q.text_hidden}
    <button
      class="k-btn k-btn--sm"
      aria-label={lm.runAgainName({ query: firstLine(q.text) })}
      disabled={again.isPending}
      onclick={() => again.mutate(q)}
    >
      {lm.runAgain()}
    </button>
  {/if}
{/snippet}

{#snippet newRows(of: NewRows<Row>, head: HTMLElement | undefined)}
  <div class="qy-new" role="status">
    {#if of.waiting.length}
      <button class="k-btn k-btn--sm" onclick={() => showNew(of, head)}>
        {lm.newRows({ count: of.waiting.length })}
      </button>
    {/if}
  </div>
{/snippet}

{#if showsLive(filters)}
  <section class="qy-live" aria-labelledby="qy-live-title">
    <h2 id="qy-live-title" tabindex="-1" bind:this={liveHead}>
      {lm.liveTitle()}
      {#if live.isSuccess}<span class="k-badge">{nf.format(liveList.shown.length)}</span>{/if}
    </h2>
    {#if live.isError}
      <ErrorState read error={live.error} onRetry={() => live.refetch()} />
    {:else if !live.isSuccess}
      <Loading lines={2} />
    {:else if liveRows.length === 0}
      <p class="qy-quiet">{lm.liveEmpty()}</p>
    {:else}
      {@render newRows(liveList, liveHead)}
      <ul class="qy-live-list">
        {#each liveList.shown as q (q.key)}
          {@const view = stateView(q.state)}
          <li class="qy-live-row">
            <span class={badgeClass(view.tone)}>{view.word}</span>
            <div class="qy-live-main">
              <!-- eslint-disable svelte/no-navigation-without-resolve -- a resolved path with a query string -->
              <a
                class="qy-text"
                href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id: q.id }) +
                  ranInSearch({ compute: q.compute_id, session: q.session })}
              >
                {listText(q.text) || q.id}
              </a>
              <!-- eslint-enable svelte/no-navigation-without-resolve -->
              <span class="qy-meta">{metaLine(q)}</span>
              {@render tagLine(q.query_tag)}
              {#if q.reported}<span class="k-badge k-badge--nodot">{m.reportedMark()}</span>{/if}
              {#if q.state === "running"}
                <span class="qy-meta">{lm.elapsedLine({ elapsed: elapsed(q) })}</span>
              {:else}
                <span class="qy-meta">{lm.queuedLine()}</span>
              {/if}
            </div>
            {#if q.cancel_by}
              <button
                class="k-btn k-btn--sm"
                aria-label={lm.cancelName({ query: firstLine(q.text) || q.id })}
                disabled={cancel.isPending}
                onclick={() => cancel.mutate(q)}
              >
                {lm.cancel()}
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
    <h2 id="qy-finished-title" tabindex="-1" bind:this={finishedHead}>{lm.finishedTitle()}</h2>
    {@render newRows(finishedList, finishedHead)}
    <DataTable
      label={lm.listLabel()}
      id="activity-queries"
      key={(q: QuerySummary) => q.key}
      {columns}
      acts={rowActs}
      list={{
        rows: finishedRows && finishedList.shown,
        complete: false,
        loading: finished.isFetchingNextPage || finished.isPlaceholderData,
        error: finished.error ?? undefined,
        retry: () => void (finished.isFetchNextPageError ? finished.fetchNextPage() : finished.refetch()),
        more: finished.hasNextPage ? () => void finished.fetchNextPage() : undefined,
      }}
      clearFilters={filtered ? clearFilters : undefined}
    >
      {#snippet empty()}
        <Empty title={lm.emptyTitle()} body={lm.emptyBody()} icon="hist" />
      {/snippet}
    </DataTable>
    {#if finishedRows?.length}<p class="qy-zone">{lm.zoneLine({ zone: zoneText(now) })}</p>{/if}
  </section>
{/if}
