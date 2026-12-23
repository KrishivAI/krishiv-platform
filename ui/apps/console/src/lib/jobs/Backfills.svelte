<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A job's backfills on its page: the open ones, and the ones that ended while the page was open, whose last state
     stays to be read. Loaded on demand, to keep the job page small. -->
<script lang="ts">
  import { SvelteSet } from "svelte/reactivity";
  import { createQuery } from "@tanstack/svelte-query";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import { backfillsQuery, isOpen } from "./backfill.ts";
  import BackfillProgress from "./BackfillProgress.svelte";

  let { ws, job, now }: { ws: string; job: string; now: number } = $props();

  const backfills = createQuery(() => backfillsQuery(ws, job));
  const seen = new SvelteSet<string>();
  $effect(() => {
    for (const b of backfills.data ?? []) if (isOpen(b)) seen.add(b.id);
  });
  const shown = $derived(backfills.data?.filter((b) => isOpen(b) || seen.has(b.id)) ?? []);
</script>

{#if backfills.isError}
  <ErrorState read error={backfills.error} onRetry={() => backfills.refetch()} />
{/if}
{#each shown as b (b.id)}<BackfillProgress {ws} backfill={b} {now} />{/each}
