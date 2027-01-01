<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One run of a pipeline, `/w/{ws}/pipelines/{id}/runs/{run}`: its state, what went wrong and each of its datasets.
     Stop while it is under way, Run again afterwards. The run is read again while it is under way. -->
<script lang="ts">
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import { tick } from "svelte";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { retryKey } from "#lib/api/retry-key.ts";
  import { badgeClass } from "#lib/computes/badge.ts";
  import { rights } from "#lib/computes/model.ts";
  import { computesQuery } from "#lib/computes/queries.ts";
  import { durationText } from "#lib/format.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as flow from "#lib/i18n/gen/pipelines-flow.ts";
  import * as l from "#lib/i18n/gen/pipelines-list.ts";
  import * as m from "#lib/i18n/gen/pipelines-runs.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { datasetHref } from "#lib/pipelines/address.ts";
  import { principalText } from "#lib/pipelines/people.ts";
  import {
    idAt,
    isList,
    pipelineQuery,
    pipelinesKey,
    runPipeline,
    runQuery,
    stopPipeline,
  } from "#lib/pipelines/queries.ts";
  import { runStateText, runStateTone, waitText } from "#lib/pipelines/runs-text.ts";
  import {
    againBody,
    firstFailed,
    going,
    ordered,
    skippedCount,
    workedMs,
    type PipelineRun,
    type RunPipeline,
  } from "#lib/pipelines/runs.ts";
  import { LIVE_POLL_MS, startedText } from "#lib/queries/live.ts";
  import { meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Facts from "#lib/ui/Facts.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import { openTab } from "#lib/ui/tabs.ts";
  import Tabs from "#lib/ui/Tabs.svelte";

  const ws = $derived(page.params.ws ?? "");
  /** The pipeline's id or its name. */
  const at = $derived(page.params.pipeline ?? "");
  const runId = $derived(page.params.run ?? "");

  const client = useQueryClient();
  const me = createQuery(() => meQuery());
  const pipeline = createQuery(() => pipelineQuery(ws, at));
  const known = $derived(idAt(at, pipeline.data));
  const id = $derived(known ?? "");
  const run = createQuery(() => ({
    ...runQuery(ws, id, runId),
    enabled: !!known,
    refetchInterval: (q: { state: { data?: PipelineRun } }) => (going(q.state.data) ? LIVE_POLL_MS : false),
  }));
  const r = $derived(run.data);
  const busy = $derived(going(r));
  /** Why it is not known whose run it is. */
  const unread = $derived(known ? undefined : pipeline.error);
  const error = $derived(unread ?? run.error);
  const missing = $derived(error instanceof ApiError && error.status === 404);
  const refreshes = $derived(ordered(r?.refreshes ?? []));
  const failed = $derived(firstFailed(r?.refreshes ?? []));
  const skipped = $derived(skippedCount(refreshes));
  const again = $derived(r && !busy && !pipeline.data?.deleted_at ? againBody(r) : undefined);
  const home = $derived(resolve("/(app)/w/[ws]/pipelines/[pipeline]", { ws, pipeline: at }));

  // A continuous run whose compute does not answer is not started elsewhere until that compute is known to be
  // stopped. Those who may stop it get the way there.
  const oldCompute = $derived(
    busy && r?.continuous && r.wait_reason === "compute_unreachable" ? r.compute_id : undefined,
  );
  // The run names the compute by its ID, and a compute is read by its name: it is looked up in the list.
  const computes = createQuery(() => ({ ...computesQuery(ws), enabled: !!oldCompute }));
  const old = $derived(computes.data?.items.find((c) => c.id === oldCompute));
  const stopOld = $derived(
    old && rights(old).stop ? resolve("/(app)/w/[ws]/computes/[compute]", { ws, compute: old.name }) : undefined,
  );

  const tab = $derived(openTab(page.url, ["datasets", "graph", "events"]));

  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), busy ? 1_000 : 60_000);
    return () => clearInterval(timer);
  });
  const time = (at: string) => startedText(at, now, locale());
  const title = $derived(r ? m.title({ time: time(r.started_at ?? r.queued_at) }) : m.titleLoading());

  function facts(r: PipelineRun) {
    const worked = workedMs(r, now);
    return [
      {
        label: r.continuous && busy ? m.factRunningSince() : m.factStarted(),
        value: r.started_at ? time(r.started_at) : m.notStarted(),
      },
      { label: m.factDuration(), value: worked === undefined ? m.none() : durationText(worked, locale()) },
      ...(r.restarts_last_hour === undefined ? [] : [{ label: m.factRestarts(), value: String(r.restarts_last_hour) }]),
      { label: m.factVersion(), value: r.version === undefined ? m.none() : String(r.version) },
      { label: m.factStartedBy(), value: principalText(r.requested_by, me.data?.id) },
      ...(r.run_as ? [{ label: m.factRunsAs(), value: r.run_as }] : []),
    ];
  }

  // What Stop did, said in the status line. Another run's page starts without it.
  let said = $state<{ run: string; text: string }>();
  let statusLine: HTMLElement | undefined = $state();
  const refresh = () =>
    client.invalidateQueries({
      queryKey: pipelinesKey(ws),
      predicate: ({ queryKey }) => !isList(queryKey) && [id, at].includes(String(queryKey[3])),
    });

  const stopKey = retryKey();
  const stop = createMutation(() => ({
    mutationFn: (of: { ws: string; id: string; run: string }) =>
      stopPipeline(of.ws, of.id, stopKey.headers({ stop: of })),
    onMutate: () => (said = undefined),
    onSuccess: async (done, of) => {
      stopKey.done();
      const text = done.cancelled === of.run ? m.stopped() : done.stopping === of.run ? m.stopAsked() : m.stopNothing();
      said = { run: of.run, text };
      // The button that had the focus may be gone.
      await tick();
      statusLine?.focus();
    },
    onSettled: refresh,
  }));

  const runKey = retryKey();
  const rerun = createMutation(() => ({
    mutationFn: (of: { ws: string; id: string; request: RunPipeline; after: string }) =>
      runPipeline(of.ws, of.id, of.request, runKey.headers(of)),
    onSuccess: async (next, of) => {
      runKey.done();
      await goto(
        resolve("/(app)/w/[ws]/pipelines/[pipeline]/runs/[run]", { ws: of.ws, pipeline: of.id, run: next.id }),
      );
    },
    onSettled: refresh,
  }));
</script>

<svelte:head>
  <title>{title} · {pipeline.data?.name ?? l.title()} · {inWorkspace(ws)}{frame.productName()}</title>
</svelte:head>

{#snippet badge()}
  {#if r}<span class={badgeClass(runStateTone(r.state))}>{runStateText(r.state)}</span>{/if}
{/snippet}
{#snippet actions()}
  {#if busy && !r?.cancel_requested}
    <button class="k-btn k-btn--danger" disabled={stop.isPending} onclick={() => stop.mutate({ ws, id, run: runId })}>
      {m.stop()}
    </button>
  {:else if again}
    <button
      class="k-btn k-btn--primary"
      disabled={rerun.isPending}
      onclick={() => rerun.mutate({ ws, id, request: again, after: runId })}
    >
      {m.runAgain()}
    </button>
  {/if}
{/snippet}

<div class="k-page k-page--wide">
  {#if missing}
    <Empty title={m.missingTitle()} body={m.missingBody()} icon="search" heading={1}>
      <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved above -->
      {#snippet actions()}<a class="k-btn" href={home}>{m.backToPipeline()}</a>{/snippet}
    </Empty>
  {:else}
    <PageHead {title} back={{ href: home, label: pipeline.data?.name ?? m.backToPipeline() }} {badge} {actions} />
    {#if run.isPending && !unread}
      <Loading lines={6} />
    {:else if !r}
      <ErrorState read {error} onRetry={() => void (unread ? pipeline : run).refetch()} />
    {:else}
      <div role="status" tabindex="-1" bind:this={statusLine}>
        {#if run.isError}
          <p class="k-callout k-callout--warn">{m.lost({ time: time(new Date(run.dataUpdatedAt).toISOString()) })}</p>
        {/if}
        {#if busy && r.cancel_requested}
          <p class="k-callout">{m.stopAsked()}</p>
        {:else if said?.run === runId}
          <p class="k-callout">{said.text}</p>
        {:else if oldCompute}
          <p class="k-callout k-callout--warn">
            {m.waitOldCompute()}
            <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved above -->
            {#if stopOld}<a href={stopOld}>{m.stopCompute()}</a>{/if}
          </p>
        {:else if busy && waitText(r.wait_reason)}
          <p class="k-callout">{waitText(r.wait_reason)}</p>
        {/if}
      </div>
      {#if stop.isError}<ErrorState error={stop.error} title={m.stopFailed()} />{/if}
      {#if rerun.isError}<ErrorState error={rerun.error} title={m.runFailed()} />{/if}

      <Facts items={facts(r)} />
      {#if r.reason}<p class="pr-line">{m.reasonLabel({ reason: r.reason })}</p>{/if}
      {#if r.full_refresh.length > 0}
        <p class="pr-line">{m.fullRefresh({ names: r.full_refresh.join(", ") })}</p>
      {/if}

      {#if r.state === "failed" || failed}
        <section class="pr-failure" aria-labelledby="pr-failure-title">
          <h2 id="pr-failure-title">{failed ? m.failedDataset({ name: failed.name }) : m.failedRun()}</h2>
          {#if r.error_message}
            <p>{r.error_message}</p>
          {:else if failed?.reason}
            <p>{failed.reason}</p>
          {/if}
          {#if r.error_message_withheld}<p>{m.errorWithheld()}</p>{/if}
          {#if failed?.error_class ?? r.error_class}<p><code>{failed?.error_class ?? r.error_class}</code></p>{/if}
          {#if skipped > 0}<p>{m.skipped({ n: skipped })}</p>{/if}
        </section>
      {/if}

      <Tabs
        label={flow.runViews()}
        tabs={[
          { id: "datasets", label: flow.tabDatasets() },
          { id: "graph", label: flow.tabGraph() },
          { id: "events", label: flow.tabEvents() },
        ]}
        current={tab}
      />
      <Lazy load={() => import("#lib/pipelines/Split.svelte")} loading={Loading}>
        {#snippet children(Split)}
          <Split {ws} pipeline={id} run={r} own>
            {#if tab === "graph"}
              <Lazy load={() => import("#lib/pipelines/Flow.svelte")} loading={Loading}>
                {#snippet children(Flow)}<Flow {ws} pipeline={id} {refreshes} used={r.version} />{/snippet}
              </Lazy>
            {:else if tab === "events"}
              <Lazy load={() => import("#lib/pipelines/Events.svelte")} loading={Loading}>
                {#snippet children(Events)}<Events {ws} pipeline={id} run={r} {busy} />{/snippet}
              </Lazy>
            {:else}
              <h2 class="pr-datasets">{m.datasetsTitle()}</h2>
              {#if refreshes.length === 0}
                <p class="pr-line">{busy && !r.started_at ? m.datasetsNotYet() : m.datasetsNone()}</p>
              {:else}
                <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
                <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.datasetsLabel()}>
                  <table class="k-grid k-grid--rows">
                    <thead>
                      <tr>
                        <th>{m.colDataset()}</th>
                        <th>{m.colState()}</th>
                        <th>{m.colMethod()}</th>
                        <th>{m.colReason()}</th>
                      </tr>
                    </thead>
                    <tbody>
                      {#each refreshes as d (d.name)}
                        <tr>
                          <td class="lead">
                            <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- this page's own address, with another query -->
                            <a href={datasetHref(page.url, d.name)} data-sveltekit-reset="false">
                              {d.name}
                            </a>
                          </td>
                          <td class="state">
                            <span class={badgeClass(runStateTone(d.state))}>{runStateText(d.state)}</span>
                          </td>
                          <td class:pr-none={!d.method}>{d.method ?? m.none()}</td>
                          <td class="pr-reason" class:pr-none={!d.reason && !d.error_class}>
                            {d.reason ?? d.error_class ?? m.none()}
                          </td>
                        </tr>
                      {/each}
                    </tbody>
                  </table>
                </div>
              {/if}
            {/if}
          </Split>
        {/snippet}
      </Lazy>
    {/if}
  {/if}
</div>

<style>
  .pr-line,
  .pr-failure p {
    color: var(--muted);
    overflow-wrap: anywhere;
  }
  .pr-failure {
    margin-block: var(--space-4);
    padding: 12px 14px;
    border-radius: var(--radius-md);
    background: var(--err-bg);
  }
  .pr-datasets {
    margin-block: var(--space-6) var(--space-3);
    font: var(--t-section);
  }
  .pr-failure h2 {
    margin: 0 0 var(--space-1);
    font: 600 15px/22px var(--font-text);
    overflow-wrap: anywhere;
  }
  .pr-failure p {
    margin-bottom: 0;
    color: var(--text);
  }
  .pr-reason {
    overflow-wrap: anywhere;
  }
  /* A phone row says only what there is. */
  @media (max-width: 767px) {
    td.pr-none {
      display: none;
    }
  }
</style>
