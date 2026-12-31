<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One schema's tables as a section of the Data page. The read is the one of the tree beside it. A schema without a
     table is not shown: it is in the tree. -->
<script lang="ts">
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { objectsQuery, type CatalogObject, type SchemaSummary } from "#lib/catalog/queries.ts";
  import * as m from "#lib/i18n/gen/data.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import More from "#lib/states/More.svelte";
  import type { Tally } from "./found.svelte.ts";
  import TableRow from "./TableRow.svelte";
  import { madeBySomebody, READ_AS_TABLE, SHARED } from "./tables.ts";

  let {
    ws,
    schema,
    title,
    tally,
    open,
    onopen,
  }: {
    ws: string;
    schema: SchemaSummary;
    title: string;
    tally: Tally;
    open: string | undefined;
    onopen: (o: CatalogObject) => void;
  } = $props();

  const uid = $props.id();
  const list = createInfiniteQuery(() => objectsQuery(ws, schema.id));
  const items = $derived((list.data?.pages ?? []).flatMap((p) => p.items));
  const tables = $derived(items.filter((o) => READ_AS_TABLE.has(o.kind)));
  const gone = $derived(list.error instanceof ApiError && list.error.status === 404);
  const failed = $derived(list.isError && !gone && !list.isFetchNextPageError);
  // Drawn in a keyed block: another schema is another component.
  // svelte-ignore state_referenced_locally
  tally.follow(schema.id, () => ({
    waiting: list.isPending,
    tables: tables.length,
    others: madeBySomebody(schema) || schema.name === SHARED ? items.length - tables.length : 0,
    failed,
    more: list.hasNextPage,
  }));
</script>

{#if tables.length > 0 || failed || (list.hasNextPage && !gone)}
  <section class="dt-schema" aria-labelledby={uid}>
    <h2 id={uid}>{title}</h2>
    {#if failed}
      <ErrorState read error={list.error} onRetry={() => list.refetch()} />
    {:else}
      {#if tables.length > 0}
        <ul class="k-list">
          {#each tables as o (o.id)}<TableRow {ws} {o} current={open === o.id} onopen={() => onopen(o)} />{/each}
        </ul>
      {/if}
      <More {list} label={m.moreTables({ name: title })} />
    {/if}
  </section>
{/if}

<style>
  h2 {
    margin: var(--space-8) 0 var(--space-2);
    font: var(--t-section);
    overflow-wrap: anywhere;
  }
  .dt-schema:first-of-type h2 {
    margin-top: var(--space-6);
  }
  .dt-schema :global(.k-list + div) {
    margin-top: var(--space-3);
  }
</style>
