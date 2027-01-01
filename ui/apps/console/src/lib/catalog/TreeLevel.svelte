<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One level of the catalog tree, read when its parent first opens: the rows of every page read so far, "Show
     more" while the server has another page, an empty or error line (with Retry) in place of rows. A failed "Show
     more" keeps the rows already shown and says so under them; its Retry reads that next page only. -->
<script lang="ts" generics="T extends { id: string }">
  import { type Snippet, untrack } from "svelte";
  import { createInfiniteQuery, type InfiniteData } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/sql.ts";
  import SupportId from "#lib/states/SupportId.svelte";
  import TreeNote from "./TreeNote.svelte";

  type Page = { items: T[]; next_page_token?: string | null };
  let {
    level: depth,
    parent = "",
    query,
    item,
    empty = m.treeEmpty(),
    onfirst,
  }: {
    /** The depth of this level's rows (1 = top). */
    level: number;
    /** The key of the row that opens this level; none for the top. */
    parent?: string;
    /** The level's infinite-query options (queries.ts), read only once this level is shown. */
    query: Parameters<
      typeof createInfiniteQuery<Page, Error, InfiniteData<Page>, readonly unknown[], string | undefined>
    >[0];
    item: Snippet<[T]>;
    /** What an empty level says, when it is not one inside a catalog. */
    empty?: string;
    /** Told once of the first rows, and whether there are more. */
    onfirst?: ((items: T[], more: boolean) => void) | undefined;
  } = $props();

  // Read through the prop each time, so a parent that passes new options (another workspace) is followed.
  const level = createInfiniteQuery(() => query());
  const items = $derived(level.data?.pages.flatMap((p) => p.items) ?? []);
  let told = false;
  $effect(() => {
    if (told || !level.data) return;
    told = true;
    untrack(() => onfirst?.(items, level.hasNextPage));
  });
  // The failed read's support id (the error line names it, as ErrorState does).
  const supportId = $derived(level.error instanceof ApiError ? level.error.supportId : undefined);
</script>

{#if level.isPending}
  <li class="k-tree-note" role="none">{m.treeLoading()}</li>
{:else if level.isError && items.length === 0}
  <TreeNote key={`n:${parent}`} level={depth} error>
    {m.treeError()}
    <button type="button" class="k-btn k-btn--sm k-btn--ghost" onclick={() => level.refetch()}>{m.treeRetry()}</button>
    {#if supportId}<SupportId id={supportId} />{/if}
  </TreeNote>
{:else if items.length === 0 && !level.hasNextPage && !level.isFetchNextPageError}
  <!-- A page may hold no rows the caller can see while a later one does: Empty only once no page is left. -->
  <li class="k-tree-note" role="none">{empty}</li>
{:else}
  <!-- Keyed by id: a refetch that puts another row at a position mounts a new row, so the tree's roving tabindex
       (CatalogTree, re-run on tree.rows) never points at a row that is gone. Ids are unique within a level across
       its pages (keyset paging); Svelte checks duplicate keys only in development. -->
  {#each items as it (it.id)}{@render item(it)}{/each}
  {#if level.isFetchNextPageError}
    <TreeNote key={`n:${parent}`} level={depth} error>
      {m.treeError()}
      <button
        type="button"
        class="k-btn k-btn--sm k-btn--ghost"
        disabled={level.isFetchingNextPage}
        onclick={() => level.fetchNextPage()}
      >
        {m.treeRetry()}
      </button>
      {#if supportId}<SupportId id={supportId} />{/if}
    </TreeNote>
  {:else if level.hasNextPage}
    <TreeNote key={`n:${parent}`} level={depth}>
      <button
        type="button"
        class="k-btn k-btn--sm k-btn--ghost"
        disabled={level.isFetchingNextPage}
        onclick={() => level.fetchNextPage()}
      >
        {m.treeShowMore()}
      </button>
    </TreeNote>
  {/if}
{/if}
