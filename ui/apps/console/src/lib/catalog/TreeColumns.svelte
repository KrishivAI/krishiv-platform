<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A table's columns in the catalog tree (leaves): name, type, and "masked" for a column the caller reads masked
. Read with the object the first time the table opens. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/sql.ts";
  import SupportId from "#lib/states/SupportId.svelte";
  import { quotePart } from "./names.ts";
  import { objectQuery } from "./queries.ts";
  import TreeNote from "./TreeNote.svelte";
  import TreeRow from "./TreeRow.svelte";

  let { ws, id, onInsert }: { ws: string; id: string; onInsert?: (text: string) => void } = $props();

  const object = createQuery(() => objectQuery(ws, id));
  const columns = $derived(object.data?.columns ?? []);
  const supportId = $derived(object.error instanceof ApiError ? object.error.supportId : undefined);
</script>

{#if object.isPending}
  <li class="k-tree-note" role="none">{m.treeLoading()}</li>
{:else if object.isError}
  <TreeNote key={`n:o:${id}`} level={4} error>
    {m.treeError()}
    <button type="button" class="k-btn k-btn--sm k-btn--ghost" onclick={() => object.refetch()}>{m.treeRetry()}</button>
    {#if supportId}<SupportId id={supportId} />{/if}
  </TreeNote>
{:else if columns.length === 0}
  <li class="k-tree-note" role="none">{m.treeNoColumns()}</li>
{:else}
  {#each columns as col (col.name)}
    <TreeRow
      key={`c:${id}:${col.name}`}
      level={4}
      name={col.name}
      insert={quotePart(col.name)}
      type={col.type}
      note={col.masked ? m.columnMasked() : undefined}
      noteTitle={m.columnMaskedTitle()}
      {onInsert}
    />
  {/each}
{/if}
