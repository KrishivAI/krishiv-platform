<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The job's runs in the section beside a run, newest first, the open one marked; a red dot says that a run failed. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { runStateView, type Run } from "#lib/jobs/model.ts";
  import { jobRunsQuery } from "#lib/jobs/queries.ts";
  import { nameText } from "#lib/jobs/when.ts";
  import { LIVE_POLL_MS } from "#lib/queries/live.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";

  let { ws, job, current, now }: { ws: string; /** The job's id. */ job: string; current: string; now: number } =
    $props();

  const list = createInfiniteQuery(() => ({
    ...jobRunsQuery(ws, job),
    refetchInterval: (q: { state: { data?: { pages: { items: Run[] }[] } } }) =>
      q.state.data?.pages.some((p) => p.items.some((r) => runStateView(r.state).busy)) ? LIVE_POLL_MS : false,
  }));
  const runs = $derived(list.data?.pages.flatMap((p) => p.items) ?? []);
  const times = $derived(runs.map((r) => r.queued_at));
</script>

<nav class="k-links jb-side" aria-label={m.runsLabel()}>
  <ul>
    {#each runs as r (r.id)}
      {@const v = runStateView(r.state)}
      <li>
        <a
          href={resolve("/(app)/w/[ws]/jobs/[job]/runs/[run]", { ws, job, run: r.id })}
          aria-current={r.id === current ? "page" : undefined}
        >
          <span class="jb-side-name">{nameText(r.queued_at, now, locale(), times) || r.id}</span>
          {#if v.tone === "err"}<span class="k-dot k-dot--err"></span>{/if}
          {#if v.tone !== "ok"}<span class="sr-only">, {v.word}</span>{/if}
        </a>
      </li>
    {/each}
  </ul>
  {#if list.isError}<ErrorState read error={list.error} onRetry={() => list.refetch()} />{/if}
  {#if list.hasNextPage}
    <button class="k-btn k-btn--sm" disabled={list.isFetchingNextPage} onclick={() => list.fetchNextPage()}>
      {m.showMore()}
    </button>
  {/if}
</nav>
