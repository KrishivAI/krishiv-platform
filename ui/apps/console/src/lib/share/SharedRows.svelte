<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The rows of a shared result in the SQL page's grid, loaded apart from the page that shows them. -->
<script lang="ts">
  import type { ComponentProps } from "svelte";
  import { heldRows } from "#lib/sql/model.ts";
  import ResultGrid from "#lib/sql/ResultGrid.svelte";
  import "#lib/sql/sql.css";

  let {
    pages,
    total,
    label,
  }: {
    pages: (Parameters<typeof heldRows>[0][number] & Pick<ComponentProps<typeof ResultGrid>, "columns">)[];
    /** All rows of the share, when known. */
    total: number | undefined;
    label: string;
  } = $props();

  const rows = $derived(heldRows(pages).rows);
</script>

<div class="grid">
  <ResultGrid columns={pages[0]?.columns ?? []} {rows} {label} rowCount={total ?? -1} />
</div>

<style>
  .grid {
    margin-block: var(--space-4);
  }
</style>
