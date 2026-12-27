<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The compute detail's Workload tab: the
     engine's resource groups as the person may see them, polled every 10 s while visible. A group is indented under
     its parent (depth classes, never an inline style: style-src 'self'); a count at its limit is bold and says so
     to a screen reader. Stopped: "stopped"; an engine without the view: which version adds it (capabilities). -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { stateView, takesSessions, type ComputeState } from "#lib/computes/model.ts";
  import { computeWorkloadQuery } from "#lib/computes/queries.ts";
  import {
    atLimit,
    bytesOrDash,
    depths,
    isClamped,
    orMore,
    ownName,
    policyText,
    usedOf,
  } from "#lib/computes/workload.ts";
  import * as m from "#lib/i18n/gen/computes.ts";
  import * as wm from "#lib/i18n/gen/computes-workload.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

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
  const q = createQuery(() => computeWorkloadQuery(ws, compute, on));
  const groups = $derived(q.data?.items ?? []);
  const depth = $derived(depths(groups));
  const count = (n: number) => new Intl.NumberFormat(locale()).format(n);
  const size = (n: number) => bytesOrDash(n, locale());
  const until = (iso: string) =>
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), timeStyle: "short" }).format(new Date(iso));
</script>

<section class="k-panel k-panel--flush" aria-labelledby="workload-h">
  <div class="k-panel-head"><h2 id="workload-h">{wm.workloadLabel()}</h2></div>
  {#if !running || (q.error instanceof ApiError && q.error.code === "KRISHIV_COMPUTE_NOT_RUNNING")}
    <!-- 409 KRISHIV_COMPUTE_NOT_RUNNING: it stopped between the page's read and this one. -->
    <div class="k-panel-body k-panel-body--text">
      <p>
        {computeState === "stopped" || running
          ? wm.workloadStopped()
          : m.viewNotRunning({ state: stateView(computeState).word })}
      </p>
    </div>
  {:else if view && !view.available}
    <div class="k-panel-body k-panel-body--text">
      <p>
        {view.since
          ? m.viewTooOld({ view: m.tabWorkload(), version: view.since })
          : m.viewMissing({ view: m.tabWorkload() })}
      </p>
    </div>
  {:else if q.isPending}
    <div class="k-panel-body k-panel-body--text"><Loading lines={3} /></div>
  {:else if q.isError}
    <div class="k-panel-body k-panel-body--text"><ErrorState read error={q.error} onRetry={() => q.refetch()} /></div>
  {:else if groups.length === 0}
    <Empty title={wm.workloadEmptyTitle()} body={wm.workloadEmptyBody()} icon="sliders" />
  {:else}
    <p class="muted c-note">{wm.workloadIntro()}</p>
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap k-grid-wrap--bare" tabindex="0" role="region" aria-label={wm.workloadLabel()}>
      <table class="k-grid k-grid--cards c-list">
        <thead>
          <tr>
            <th>{wm.colGroup()}</th>
            <th class="c-opt">{wm.colClass()}</th>
            <th class="c-opt">{wm.colScheduling()}</th>
            <th class="num">{wm.colRunning()}</th>
            <th class="num">{wm.colQueued()}</th>
            <th class="num">{wm.colMemoryInUse()}</th>
            <th class="num c-opt2">{wm.colPerQuery()}</th>
            <th class="num c-opt2">{wm.colScanned()}</th>
          </tr>
        </thead>
        <tbody>
          {#each groups as g (g.group_id)}
            {@const runFull = atLimit(g.running, g.hard_concurrency_limit)}
            {@const queueFull = atLimit(g.queued, g.max_queued, true)}
            <tr>
              <td class="lead" data-label={wm.colGroup()}>
                <span class="mono c-depth c-depth-{Math.min(depth.get(g.group_id) ?? 0, 6)}" title={g.group_id}>
                  {ownName(g)}
                </span>
                {#if g.state !== "active"}<span class="k-badge">{wm.groupRemoved()}</span>{/if}
              </td>
              <td class="c-opt" data-label={wm.colClass()}>{g.workload_class}</td>
              <td class="c-opt" data-label={wm.colScheduling()}>{policyText(g)}</td>
              <td class="num" data-label={wm.colRunning()}>
                <span class={[runFull && "c-full"]}>
                  {usedOf(g.running, g.hard_concurrency_limit, count, [
                    isClamped(g, "running"),
                    isClamped(g, "hard_concurrency_limit"),
                  ])}
                </span>
                {#if runFull}<span class="sr-only">{wm.atLimit()}</span>{/if}
              </td>
              <td class="num" data-label={wm.colQueued()}>
                <span class={[queueFull && "c-full"]}>
                  {usedOf(g.queued, g.max_queued, count, [isClamped(g, "queued"), isClamped(g, "max_queued")])}
                </span>
                {#if queueFull}<span class="sr-only">{wm.atLimit()}</span>{/if}
              </td>
              <td class="num" data-label={wm.colMemoryInUse()}>
                {usedOf(g.memory_reserved_bytes, g.soft_memory_limit_bytes, size, [
                  isClamped(g, "memory_reserved_bytes"),
                  isClamped(g, "soft_memory_limit_bytes"),
                ])}
              </td>
              <td class="num c-opt2" data-label={wm.colPerQuery()}>
                {orMore(
                  bytesOrDash(g.per_query_memory_limit_bytes, locale()),
                  isClamped(g, "per_query_memory_limit_bytes"),
                )}
              </td>
              <td class="num c-opt2" data-label={wm.colScanned()}>
                {#if g.scan_quota_bytes == null}—{:else}
                  {usedOf(g.scan_bytes_in_window ?? 0, g.scan_quota_bytes, size, [
                    isClamped(g, "scan_bytes_in_window"),
                    isClamped(g, "scan_quota_bytes"),
                  ])}
                  {#if g.scan_window_resets_at}<span class="sub">
                      {wm.scanUntil({ time: until(g.scan_window_resets_at) })}
                    </span>{/if}
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    <p class="muted c-note">{wm.workloadNote()}</p>
  {/if}
</section>
