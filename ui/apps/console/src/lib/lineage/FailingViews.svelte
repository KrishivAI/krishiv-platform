<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- In the windows that rename or drop an object: the views that fail after it. It advises and never stops the change: a
     list that is late or cannot be read says so and leaves the button alone. -->
<script lang="ts">
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/lineage.ts";
  import { retry } from "#lib/i18n/gen/states.ts";
  import { usedByQuery } from "./lineage.ts";
  import Views from "./Views.svelte";

  let {
    ws,
    node,
    of,
    table,
    intro,
  }: {
    ws: string;
    node: string;
    of: string;
    table: boolean;
    /** What happens to the views below it; said only when there are some. */
    intro: string;
  } = $props();

  // Read each time the window opens: a list kept from an earlier look could miss what came since, so it is not shown
  // while the new one is read.
  const uses = createInfiniteQuery(() => ({
    ...usedByQuery(ws, node),
    staleTime: 0,
    refetchOnMount: "always" as const,
    refetchOnWindowFocus: false,
    retry: false,
  }));
  const reading = $derived(uses.isFetching && !uses.isFetchingNextPage);
  const some = $derived((uses.data?.pages[0]?.items.length ?? 0) > 0);
</script>

<div class="stack" role="status" aria-busy={reading}>
  {#if reading}
    <p>{m.viewsLoading()}</p>
  {:else if uses.isError && !uses.isFetchNextPageError}
    <p>{m.viewsFailed()}</p>
    <div><button class="k-btn k-btn--sm" type="button" onclick={() => void uses.refetch()}>{retry()}</button></div>
  {:else if uses.data}
    {#if some}<p class="intro">{intro}</p>{/if}
    <Views {ws} {uses} {of} {table} />
  {/if}
</div>

<style>
  /* Room between the sentence and the first line of the list. */
  .intro {
    margin: 0 0 12px;
  }
</style>
