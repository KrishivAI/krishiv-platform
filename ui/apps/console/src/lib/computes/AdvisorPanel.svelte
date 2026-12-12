<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- The compute detail's Advisor tab:
     per table, the partition column the query history suggests, then the other candidates. Reading the advice
     reads the history, so the tab asks when it opens and on "Read the history again", never on a timer. Stopped:
     the history cannot be read; an engine without the view: which version adds it (capabilities). -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { filterTables, ranked, share } from "#lib/computes/advisor.ts";
  import { stateView, takesSessions, type ComputeState } from "#lib/computes/model.ts";
  import { computeAdviceQuery } from "#lib/computes/queries.ts";
  import * as m from "#lib/i18n/gen/computes.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  let {
    ws,
    compute,
    computeState,
    view,
  }: {
    ws: string;
    compute: string;
    computeState: ComputeState;
    view: { available: boolean; since?: string | null } | undefined;
  } = $props();

  const running = $derived(takesSessions(computeState));
  const on = $derived(running && (view?.available ?? true));
  const q = createQuery(() => computeAdviceQuery(ws, compute, on));
  let filter = $state("");
  const tables = $derived(q.data?.items ?? []);
  const shown = $derived(filterTables(tables, filter));
  const count = (n: number) => new Intl.NumberFormat(locale()).format(n);
</script>

<section class="k-panel k-panel--flush" aria-labelledby="advisor-h">
  <div class="k-panel-head"><h2 id="advisor-h">{m.advisorLabel()}</h2></div>
  {#if view && !view.available}
    <div class="k-panel-body">
      <p>
        {view.since
          ? m.viewTooOld({ view: m.tabAdvisor(), version: view.since })
          : m.viewMissing({ view: m.tabAdvisor() })}
      </p>
    </div>
  {:else if !running || (q.error instanceof ApiError && q.error.code === "KRISHIV_COMPUTE_NOT_RUNNING")}
    <!-- 409 KRISHIV_COMPUTE_NOT_RUNNING: it stopped between the page's read and this one. -->
    <div class="k-panel-body">
      <p>
        {computeState === "stopped" || running
          ? m.advisorStopped()
          : m.viewNotRunning({ state: stateView(computeState).word })}
      </p>
    </div>
  {:else if q.isPending}
    <div class="k-panel-body"><Loading lines={3} /></div>
  {:else if q.isError}
    <div class="k-panel-body"><ErrorState read error={q.error} onRetry={() => q.refetch()} /></div>
  {:else if tables.length === 0}
    <Empty title={m.advisorEmptyTitle()} body={m.advisorEmptyBody()} icon="info" />
  {:else}
    <p class="muted c-note">{m.advisorIntro()}</p>
    <div class="q-filters c-note">
      <div class="k-input-icon">
        <Icon name="search" />
        <input
          class="k-input"
          type="search"
          aria-label={m.advisorFilter()}
          placeholder={m.advisorFilter()}
          bind:value={filter}
        />
      </div>
      <button class="k-btn k-btn--sm" disabled={q.isFetching} onclick={() => q.refetch()}>
        {q.isFetching ? m.advisorReading() : m.advisorReread()}
      </button>
      {#if shown.length !== tables.length}
        <span class="muted">{m.advisorShown({ shown: shown.length, total: tables.length })}</span>
      {/if}
    </div>
    {#if shown.length === 0}
      <p class="c-note">{m.advisorNoMatch()}</p>
    {:else}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap k-grid-wrap--bare" tabindex="0" role="region" aria-label={m.advisorLabel()}>
        <table class="k-grid k-grid--cards c-list">
          <thead>
            <tr>
              <th>{m.colTable()}</th>
              <th>{m.colPartitionBy()}</th>
              <th class="num">{m.colFilteringQueries()}</th>
              <th class="num c-opt2">{m.colPartitions()}</th>
              <th class="num">{m.colBytesSkipped()}</th>
              <th class="c-opt">{m.colOtherCandidates()}</th>
            </tr>
          </thead>
          <tbody>
            {#each shown as t (t.table_name)}
              {@const r = ranked(t)}
              <tr>
                <td class="lead" data-label={m.colTable()}><span class="mono c-wrap">{t.table_name}</span></td>
                <td data-label={m.colPartitionBy()}><span class="mono c-wrap">{r.best?.column_name ?? "—"}</span></td>
                <td class="num" data-label={m.colFilteringQueries()}>
                  {r.best ? m.queriesOf({ queries: count(r.best.column_queries), total: count(t.table_queries) }) : "—"}
                </td>
                <td class="num c-opt2" data-label={m.colPartitions()}>{r.best ? count(r.best.partitions) : "—"}</td>
                <td class="num" data-label={m.colBytesSkipped()}>
                  {r.best ? share(r.best.pruned_fraction, locale()) : "—"}
                </td>
                <td class="c-opt" data-label={m.colOtherCandidates()}>
                  {#if r.others.length === 0}—{:else}
                    <ul class="c-candidates">
                      {#each r.others as o (o.rank)}
                        <li>
                          <span class="mono">{o.column_name}</span>
                          <span class="muted">
                            {m.candidateLine({
                              queries: count(o.column_queries),
                              partitions: count(o.partitions),
                              share: share(o.pruned_fraction, locale()),
                            })}
                          </span>
                        </li>
                      {/each}
                    </ul>
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
    {#if q.data.truncated}<p class="muted c-note">{m.advisorTruncated()}</p>{/if}
    <p class="muted c-note">{m.advisorNote()}</p>
  {/if}
</section>
