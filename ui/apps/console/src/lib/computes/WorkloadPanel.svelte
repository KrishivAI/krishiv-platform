<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- On a compute's page: the engine's resource groups as the person may see them, read again every 10 s while visible.
     Nothing is here while there are none, or when the compute stopped meanwhile. A group is indented under its parent
     (depth classes, never an inline style: style-src 'self'); a count at its limit is bold and says so to a screen
     reader. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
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
  import * as wm from "#lib/i18n/gen/computes-workload.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";

  let { ws, compute }: { ws: string; compute: string } = $props();

  const q = createQuery(() => computeWorkloadQuery(ws, compute, true));
  // 409 KRISHIV_COMPUTE_NOT_RUNNING: it stopped between the page's read and this one.
  const stopped = $derived(q.error instanceof ApiError && q.error.code === "KRISHIV_COMPUTE_NOT_RUNNING");
  const groups = $derived(q.data?.items ?? []);
  const depth = $derived(depths(groups));
  const count = (n: number) => new Intl.NumberFormat(locale()).format(n);
  const size = (n: number) => bytesOrDash(n, locale());
  const until = (iso: string) =>
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), timeStyle: "short" }).format(new Date(iso));

  type Group = (typeof groups)[number];
  const perQuery = (g: Group) =>
    orMore(bytesOrDash(g.per_query_memory_limit_bytes, locale()), isClamped(g, "per_query_memory_limit_bytes"));
  function scanned(g: Group) {
    const used = usedOf(g.scan_bytes_in_window ?? 0, g.scan_quota_bytes, size, [
      isClamped(g, "scan_bytes_in_window"),
      isClamped(g, "scan_quota_bytes"),
    ]);
    const end = g.scan_window_resets_at;
    return end ? wm.scannedUntil({ used, time: until(end) }) : wm.scanned({ used });
  }
</script>

{#if q.isError && !q.data && !stopped}
  <section class="k-part" aria-labelledby="workload-h">
    <h2 id="workload-h">{wm.workloadLabel()}</h2>
    <ErrorState read error={q.error} onRetry={() => void q.refetch()} />
  </section>
{:else if groups.length > 0 && !stopped}
  <section class="k-part" aria-labelledby="workload-h">
    <h2 id="workload-h">{wm.workloadLabel()}</h2>
    <p class="muted c-note">{wm.workloadIntro()}</p>
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap k-grid-wrap--bare" tabindex="0" role="region" aria-label={wm.workloadLabel()}>
      <table class="k-grid k-grid--cards c-list">
        <thead>
          <tr>
            <th>{wm.colGroup()}</th>
            <th class="num">{wm.colRunning()}</th>
            <th class="num">{wm.colQueued()}</th>
            <th class="num">{wm.colMemoryInUse()}</th>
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
                <span class="c-sub c-depth-{Math.min(depth.get(g.group_id) ?? 0, 6)}">
                  {wm.groupLine({ kind: g.workload_class, policy: policyText(g) })}
                </span>
              </td>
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
                <div>
                  {usedOf(g.memory_reserved_bytes, g.soft_memory_limit_bytes, size, [
                    isClamped(g, "memory_reserved_bytes"),
                    isClamped(g, "soft_memory_limit_bytes"),
                  ])}
                  {#if g.per_query_memory_limit_bytes != null}
                    <span class="c-sub">{wm.perQuery({ limit: perQuery(g) })}</span>
                  {/if}
                  {#if g.scan_quota_bytes != null}<span class="c-sub">{scanned(g)}</span>{/if}
                </div>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    <p class="muted c-note">{wm.workloadNote()}</p>
  </section>
{/if}
