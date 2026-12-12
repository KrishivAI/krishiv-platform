<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- One level of the catalog tree, read when its parent first opens: the rows of every page read so far, "Show
     more" while the server has another page, an empty or error line (with Retry) in place of rows. A failed "Show
     more" keeps the rows already shown and says so under them; its Retry reads that next page only. -->
<script lang="ts" generics="T extends { id: string }">
  import type { Snippet } from "svelte";
  import { createInfiniteQuery, type InfiniteData } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/sql.ts";

  type Page = { items: T[]; next_page_token?: string | null };
  let {
    query,
    item,
  }: {
    /** The level's infinite-query options (queries.ts), read only once this level is shown. */
    query: Parameters<
      typeof createInfiniteQuery<Page, Error, InfiniteData<Page>, readonly unknown[], string | undefined>
    >[0];
    item: Snippet<[T]>;
  } = $props();

  // Read through the prop each time, so a parent that passes new options (another workspace) is followed.
  const level = createInfiniteQuery(() => query());
  const items = $derived(level.data?.pages.flatMap((p) => p.items) ?? []);
</script>

{#if level.isPending}
  <li class="k-tree-note" role="none">{m.treeLoading()}</li>
{:else if level.isError && items.length === 0}
  <li class="k-tree-note err" role="none">
    {m.treeError()}
    <button type="button" class="k-btn k-btn--sm k-btn--ghost" onclick={() => level.refetch()}>{m.treeRetry()}</button>
  </li>
{:else if items.length === 0 && !level.hasNextPage && !level.isFetchNextPageError}
  <!-- A page may hold no rows the caller can see while a later one does: Empty only once no page is left. -->
  <li class="k-tree-note" role="none">{m.treeEmpty()}</li>
{:else}
  <!-- Keyed by id: a refetch that puts another row at a position mounts a new row, so the tree's roving tabindex
       (CatalogTree, re-run on tree.rows) never points at a row that is gone. Ids are unique within a level across
       its pages (keyset paging); Svelte checks duplicate keys only in development. -->
  {#each items as it (it.id)}{@render item(it)}{/each}
  {#if level.isFetchNextPageError}
    <li class="k-tree-note err" role="none">
      {m.treeError()}
      <button
        type="button"
        class="k-btn k-btn--sm k-btn--ghost"
        disabled={level.isFetchingNextPage}
        onclick={() => level.fetchNextPage()}
      >
        {m.treeRetry()}
      </button>
    </li>
  {:else if level.hasNextPage}
    <li class="k-tree-note" role="none">
      <button
        type="button"
        class="k-btn k-btn--sm k-btn--ghost"
        disabled={level.isFetchingNextPage}
        onclick={() => level.fetchNextPage()}
      >
        {m.treeShowMore()}
      </button>
    </li>
  {/if}
{/if}
