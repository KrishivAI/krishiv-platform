<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Under a list read a page at a time: the button that reads the next page, or that page's error with its retry.
     The rows read so far stay above it, so the list itself shows `ErrorState` only for a failure that is not the
     next page's (`isError && !isFetchNextPageError`). -->
<script lang="ts">
  import ErrorState from "./ErrorState.svelte";

  let {
    list,
    label,
  }: {
    /** The list's infinite query. */
    list: {
      readonly error: unknown;
      readonly hasNextPage: boolean;
      readonly isFetchingNextPage: boolean;
      readonly isFetchNextPageError: boolean;
      fetchNextPage: () => unknown;
    };
    label: string;
  } = $props();

  function more() {
    if (!list.isFetchingNextPage) void list.fetchNextPage();
  }
</script>

{#if list.isFetchNextPageError}
  <ErrorState error={list.error} onRetry={more} />
{:else if list.hasNextPage}
  <div>
    <button class="k-btn" type="button" disabled={list.isFetchingNextPage} onclick={more}>{label}</button>
  </div>
{/if}
