<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One backfill on its job's page: how many of its runs are over, the failed and running ones first, and a button
     that cancels the queued ones and lets the running ones finish. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, body } from "#lib/api/client.ts";
  import { badgeClass } from "#lib/computes/model.ts";
  import { durationText } from "#lib/format.ts";
  import * as jobs from "#lib/i18n/gen/jobs.ts";
  import * as m from "#lib/i18n/gen/jobs-backfill.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { aboutText } from "./about.ts";
  import { backfillRunsQuery, isOpen, progressOf, rangeOf, stepText, timeLeft, type Backfill } from "./backfill.ts";
  import { jobKeys } from "./keys.ts";
  import { runStateView, runTook, type Run } from "./model.ts";

  let { ws, backfill: b, now }: { ws: string; backfill: Backfill; now: number } = $props();

  const id = $props.id();
  const client = useQueryClient();
  const loc = $derived(locale());
  const live = $derived(isOpen(b));
  const done = $derived(progressOf(b));
  const runs = createQuery(() => backfillRunsQuery(ws, b.id, live));
  // The polling stops with the backfill, and its last read may be older than the last runs' ends: one more read.
  let wasLive = false;
  $effect(() => {
    if (wasLive && !live) void client.invalidateQueries({ queryKey: jobKeys.backfillRuns(ws, b.id) });
    wasLive = live;
  });
  // The page's clock ticks once a minute, and the runs are read more often than that.
  const at = $derived(Math.max(now, runs.dataUpdatedAt));
  const left = $derived(timeLeft(b, at));
  const took = (r: Run) => {
    const ms = runTook(r, at);
    return ms === undefined ? jobs.noValue() : durationText(ms, loc);
  };
  const stateLine = $derived(
    b.state === "creating"
      ? m.backfillCreating()
      : b.state === "stopping"
        ? m.backfillStopping({ count: b.runs.running })
        : b.state === "stopped"
          ? m.backfillStopped()
          : b.state === "finished"
            ? m.backfillFinished()
            : left === undefined
              ? undefined
              : aboutText(left, "left"),
  );

  const stop = createMutation(() => ({
    mutationFn: async () =>
      body(
        await api.POST("/api/v1/w/{ws}/backfills/{backfill}:cancel", {
          params: { path: { ws, backfill: b.id } },
          body: { force: false },
        }),
      ),
    onSuccess: (after: Backfill) =>
      client.setQueryData<Backfill[]>(jobKeys.backfills(ws, b.job_id), (all) =>
        all?.map((one) => (one.id === after.id ? after : one)),
      ),
    onSettled: () => {
      void client.invalidateQueries({ queryKey: jobKeys.backfills(ws, b.job_id) });
      void client.invalidateQueries({ queryKey: jobKeys.backfillRuns(ws, b.id) });
      void client.invalidateQueries({ queryKey: jobKeys.jobRuns(ws, b.job_id) });
    },
  }));
</script>

<section class="k-panel k-panel-body stack jb-backfill" aria-labelledby="{id}-h">
  <div class="jb-backfill-head">
    <h2 id="{id}-h">{m.backfillRange(rangeOf(b, loc))}</h2>
    {#if b.state === "creating" || b.state === "running"}
      <button class="k-btn" disabled={stop.isPending} onclick={() => stop.mutate()}>{m.backfillStop()}</button>
    {/if}
  </div>
  <dl class="jb-counts">
    <div>
      <dt>{jobs.stateSucceeded()}</dt>
      <dd>{b.runs.succeeded}</dd>
    </div>
    <div>
      <dt>{jobs.stateRunning()}</dt>
      <dd>{b.runs.running}</dd>
    </div>
    <div>
      <dt>{jobs.stateQueued()}</dt>
      <dd>{b.runs.queued}</dd>
    </div>
    <div>
      <dt>{jobs.stateFailed()}</dt>
      <dd>{b.runs.failed}</dd>
    </div>
    {#if b.runs.cancelled > 0}<div>
        <dt>{jobs.stateCancelled()}</dt>
        <dd>{b.runs.cancelled}</dd>
      </div>{/if}
  </dl>
  {#if done.total > 0}
    <div>
      <progress class="k-bar" max={done.total} value={done.over} aria-label={m.backfillBar()}></progress>
      <p>{m.backfillOver({ done: done.over, total: done.total })}</p>
    </div>
  {/if}
  <p role="status">{stateLine ?? ""}</p>
  {#if b.state === "running"}
    <p class="jb-quiet">{m.backfillBehind()} {m.backfillStopKeeps({ count: b.runs.running })}</p>
  {/if}
  {#if stop.isError}<ErrorState error={stop.error} title={m.backfillStopFailed()} />{/if}

  {#if runs.isError}
    <ErrorState read error={runs.error} onRetry={() => runs.refetch()} />
  {:else if !runs.data}
    <Loading lines={3} />
  {:else if runs.data.length > 0}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.backfillRunsLabel(rangeOf(b, loc))}>
      <table class="k-grid k-grid--cards">
        <thead>
          <tr>
            <th>{m.colDay()}</th>
            <th>{jobs.colRun()}</th>
            <th>{jobs.colState()}</th>
            <th>{jobs.colTook()}</th>
          </tr>
        </thead>
        <tbody>
          {#each runs.data as r (r.id)}
            {@const v = runStateView(r.state)}
            <tr>
              <td class="lead" data-label={m.colDay()}>
                {r.fire_time ? stepText(r.fire_time, b.step, b.time_zone, loc) : jobs.noValue()}
              </td>
              <td data-label={jobs.colRun()}>
                <a href={resolve("/(app)/w/[ws]/jobs/[job]/runs/[run]", { ws, job: b.job_id, run: r.id })}>{r.id}</a>
              </td>
              <td data-label={jobs.colState()}><span class={badgeClass(v.tone)}>{v.word}</span></td>
              <td data-label={jobs.colTook()}>{took(r)}</td>
            </tr>
          {/each}
        </tbody>
      </table>
      {#if runs.data.length < done.total}
        <p class="k-grid-foot">{m.backfillRows({ n: runs.data.length, total: done.total })}</p>
      {/if}
    </div>
  {/if}
</section>
