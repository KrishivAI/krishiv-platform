<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What a page shows, and beside it the panel of the dataset that is in the address: a column of its own on a wide
     screen, a drawer over the page on a smaller one (`DatasetPanel.svelte`). -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import { page } from "$app/state";
  import Lazy from "#lib/states/Lazy.svelte";
  import { pickedDataset } from "./address.ts";
  import type { PipelineRun } from "./runs.ts";

  let {
    ws,
    pipeline,
    run,
    own = false,
    children,
  }: {
    ws: string;
    pipeline: string;
    /** The run whose states the page shows. */
    run?: PipelineRun;
    /** The page is about that run: the panel then says how the run refreshed the dataset. */
    own?: boolean;
    children: Snippet;
  } = $props();

  const name = $derived(pickedDataset(page.url));
  const panel = () => import("./DatasetPanel.svelte");
</script>

<div class="pl-split" class:pl-split--open={name}>
  <div class="pl-split-main">{@render children()}</div>
  {#if name}
    <Lazy load={panel}>
      {#snippet children(DatasetPanel)}
        <DatasetPanel {ws} {pipeline} {name} {run} {own} />
      {/snippet}
    </Lazy>
  {/if}
</div>

<style>
  .pl-split-main {
    min-width: 0;
  }
  @media (min-width: 1600px) {
    .pl-split--open {
      display: grid;
      grid-template-columns: minmax(0, 1fr) 480px;
      gap: var(--space-6);
      align-items: start;
    }
  }
</style>
