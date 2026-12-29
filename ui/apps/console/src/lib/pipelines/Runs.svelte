<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The runs of a pipeline, newest first. The page above reads them again while one is under way (`liveRunsQuery`). -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import { badgeClass } from "#lib/computes/badge.ts";
  import { durationText } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/pipelines-runs.ts";
  import * as pages from "#lib/i18n/gen/pipelines.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { startedText } from "#lib/queries/live.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { principalText } from "./people.ts";
  import { liveRunsQuery } from "./queries.ts";
  import { runStateText, runStateTone } from "./runs-text.ts";
  import { going, workedMs, type PipelineRun } from "./runs.ts";

  let { ws, pipeline, me, undeployed }: { ws: string; pipeline: string; me: string | undefined; undeployed: boolean } =
    $props();

  const runs = createInfiniteQuery(() => liveRunsQuery(ws, pipeline));
  const rows = $derived(runs.data?.pages.flatMap((p) => p.items) ?? []);

  let now = $state(Date.now());
  const busy = $derived(rows.some(going));
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), busy ? 1_000 : 60_000);
    return () => clearInterval(timer);
  });

  const datasets = (r: PipelineRun) =>
    r.all_datasets
      ? m.allDatasets()
      : r.datasets.length === 0
        ? m.hiddenDatasets()
        : r.datasets.length === 1
          ? r.datasets[0]
          : m.datasetCount({ n: r.datasets.length });
  function duration(r: PipelineRun): string {
    const ms = workedMs(r, now);
    return ms === undefined ? m.none() : durationText(ms, locale());
  }
</script>

{#if runs.isPending}
  <Loading lines={4} />
{:else if runs.isError && rows.length === 0}
  <ErrorState read error={runs.error} onRetry={() => void runs.refetch()} />
{:else if rows.length === 0}
  <Empty title={m.noRunsTitle()} body={undeployed ? m.noRunsDeploy() : m.noRunsBody()} icon="hist" heading={2} />
{:else}
  {#if runs.isRefetchError}
    <p class="k-callout k-callout--warn" role="status">
      {m.lost({ time: startedText(new Date(runs.dataUpdatedAt).toISOString(), now, locale()) })}
    </p>
  {/if}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.runsLabel()}>
    <table class="k-grid k-grid--rows">
      <thead>
        <tr>
          <th>{m.colRun()}</th>
          <th>{m.colState()}</th>
          <th>{m.colDuration()}</th>
          <th>{m.colStartedBy()}</th>
          <th class="wide">{m.colDatasets()}</th>
        </tr>
      </thead>
      <tbody>
        {#each rows as r (r.id)}
          <tr>
            <td class="lead">
              <a href={resolve("/(app)/w/[ws]/pipelines/[pipeline]/runs/[run]", { ws, pipeline, run: r.id })}>
                <time datetime={r.started_at ?? r.queued_at}>
                  {startedText(r.started_at ?? r.queued_at, now, locale())}
                </time>
              </a>
            </td>
            <td class="state">
              <span class={badgeClass(runStateTone(r.state))}>{runStateText(r.state)}</span>
            </td>
            <td>{duration(r)}</td>
            <td>{principalText(r.requested_by, me)}</td>
            <td class="wide">{datasets(r)}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
  {#if runs.isFetchNextPageError}<ErrorState error={runs.error} />{/if}
  {#if runs.hasNextPage}
    <p>
      <button class="k-btn" disabled={runs.isFetchingNextPage} onclick={() => void runs.fetchNextPage()}>
        {pages.loadMore()}
      </button>
    </p>
  {/if}
{/if}
