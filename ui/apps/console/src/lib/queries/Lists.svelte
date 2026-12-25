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
  import { keys } from "#lib/query.ts";
  import {
    showsFinished,
    showsLive,
    stateView,
    type Filters,
    type Notice,
    type QuerySummary,
  } from "#lib/queries/model.ts";
  import { startedText } from "#lib/queries/time.ts";
  import { firstLine, listText, sourceText, windowWord, zoneText } from "#lib/queries/words.ts";
  import { cancelQuery, openAgain } from "#lib/queries/queries.ts";
  import { encodePath } from "#lib/sql/saved.ts";
  import Empty from "#lib/states/Empty.svelte";

  type Row = QuerySummary & { key: string };
  let {
    ws,
    filters,
    liveRows,
    finishedRows,
    finished,
    now,
    filtered,
    clearFilters,
    onfailed,
  }: {
    ws: string;
    filters: Filters;
    liveRows: Row[];
    finishedRows: Row[];
    finished: { hasNextPage: boolean; isFetchingNextPage: boolean; fetchNextPage: () => unknown };
    now: number;
    filtered: boolean;
    clearFilters: () => void;
    /** What an action could not do, for the page's notice; `undefined` when a new one starts. */
    onfailed: (notice: Notice | undefined) => void;
  } = $props();

  const client = useQueryClient();
  const nf = $derived(new Intl.NumberFormat(locale()));
  const loc = $derived(locale());

  const elapsed = (q: QuerySummary) => {
    const since = Date.parse(q.started_at ?? q.submitted_at ?? "");
    return Number.isFinite(since) ? durationText(Math.max(0, now - since), loc) : m.noValue();
  };
  const metaLine = (q: QuerySummary) =>
    lm.liveMeta({ person: q.person, source: sourceText(q.source, q.source_name), compute: q.compute });

  const reason = (e: unknown) => (e instanceof Error ? e.message : String(e));

  // Cancel: only your own console statement's query (`cancel_by`), so at once, without a question.
  const cancel = createMutation(() => ({
    mutationFn: (q: QuerySummary) => cancelQuery(ws, q.cancel_by ?? ""),
    onMutate: () => onfailed(undefined),
    onSuccess: (stopped: boolean) => {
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
    mutationFn: (q: QuerySummary) => openAgain(ws, q),
    onMutate: () => onfailed(undefined),
    onSuccess: (path: string) => goto(resolve("/(app)/w/[ws]/sql/[...file]", { ws, file: encodePath(path) })),
    onError: (error: unknown) => onfailed({ title: lm.runAgainFailed({ reason: reason(error) }), error }),
  }));
</script>

{#snippet more()}
  {#if finished.hasNextPage}
    <button class="k-btn k-btn--sm" disabled={finished.isFetchingNextPage} onclick={() => finished.fetchNextPage()}>
      {lm.showMore()}
    </button>
  {/if}
{/snippet}

{#if showsLive(filters)}
  <section class="qy-live" aria-labelledby="qy-live-title">
    <h2 id="qy-live-title">
      {lm.liveTitle()} <span class="k-badge">{nf.format(liveRows.length)}</span>
    </h2>
    {#if liveRows.length === 0}
      <p class="qy-quiet">{lm.liveEmpty()}</p>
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
  <section aria-labelledby="qy-finished-title">
    <h2 id="qy-finished-title">{lm.finishedTitle()}</h2>
    {#if finishedRows.length === 0}
      <!-- Pages of live rows alone may come before the ended ones: "Show more" reads on even with none shown. -->
      {#if filtered}
        <Empty title={lm.noMatchTitle()} body={lm.noMatchBody()} icon="search">
          {#snippet actions()}
            <button class="k-btn" onclick={clearFilters}>{lm.clearFilters()}</button>
            {@render more()}
          {/snippet}
        </Empty>
      {:else if finished.hasNextPage}
        <Empty title={lm.emptyTitle()} body={lm.emptyBody()} icon="hist">
          {#snippet actions()}{@render more()}{/snippet}
        </Empty>
      {:else}
        <Empty title={lm.emptyTitle()} body={lm.emptyBody()} icon="hist" />
      {/if}
    {:else}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap" tabindex="0" role="region" aria-label={lm.listLabel()}>
        <table class="k-grid k-grid--cards qy-list">
          <thead>
            <tr>
              <th>{lm.colStatus()}</th>
              <th>{lm.colQuery()}</th>
              <th class="c-opt">{lm.colSource()}</th>
              <th class="c-opt">{lm.colCompute()}</th>
              <th>{lm.colStarted()}</th>
              <th class="num">{lm.colDuration()}</th>
              <th class="num c-opt2">{lm.colRows()}</th>
              <th class="num c-opt2">{lm.colRead()}</th>
              <th><span class="sr-only">{lm.colActions()}</span></th>
            </tr>
          </thead>
          <tbody>
            {#each finishedRows as q (q.key)}
              {@const view = stateView(q.state)}
              <tr>
                <td data-label={lm.colStatus()}><span class={badgeClass(view.tone)}>{view.word}</span></td>
                <td class="lead qy-cell-text" data-label={lm.colQuery()}>
                  <a class="qy-text" href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id: q.id })}>
                    {listText(q.text) || q.id}
                  </a>
                  {#if q.reported}<span class="k-badge k-badge--nodot">{m.reportedMark()}</span>{/if}
                  {#if q.error_class}<code class="qy-error">{q.error_class}</code>{/if}
                </td>
                <td class="c-opt" data-label={lm.colSource()}>{sourceText(q.source, q.source_name)}</td>
                <td class="c-opt" data-label={lm.colCompute()}>{q.compute}</td>
                <td data-label={lm.colStarted()}>{startedText(q.started_at ?? q.submitted_at ?? "", now, loc)}</td>
                <td class="num" data-label={lm.colDuration()}>
                  {q.wall_ms == null ? m.noValue() : durationText(q.wall_ms, loc)}
                </td>
                <td class="num c-opt2" data-label={lm.colRows()}>
                  {q.rows == null ? m.noValue() : nf.format(q.rows)}
                </td>
                <td class="num c-opt2" data-label={lm.colRead()}>
                  {q.bytes_read == null ? m.noValue() : dataBytes(q.bytes_read, loc)}
                </td>
                <td data-label={lm.colActions()}>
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
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
        <div class="k-grid-foot">
          <span>
            {lm.shownLine({ shown: nf.format(finishedRows.length), window: windowWord(filters.time) })}
          </span>
          {@render more()}
          <span class="qy-zone">{lm.zoneLine({ zone: zoneText(now) })}</span>
        </div>
      </div>
    {/if}
  </section>
{/if}
