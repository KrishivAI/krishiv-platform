<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One table of a copy against the live one: how many rows each has, and the columns that differ. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/pipelines-copy.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { columnLine, columnTypes, type TableDiff } from "./copies.ts";

  let { table, mine }: { table: TableDiff; mine: boolean } = $props();

  const number = $derived(new Intl.NumberFormat(locale()));
  const counts = $derived(
    [
      { name: mine ? m.yours() : m.theCopy(), count: table.rows?.copy },
      { name: m.live(), count: table.rows?.production },
    ].flatMap(({ name, count }) => (count === undefined ? [] : [{ name, count }])),
  );
</script>

{#if counts.length > 0}
  <section class="jb-part" aria-labelledby="pc-rows">
    <h2 id="pc-rows">{m.tableRows()}</h2>
    <ul class="k-list" aria-labelledby="pc-rows">
      {#each counts as c (c.name)}<ListRow name={c.name} end={number.format(c.count)} />{/each}
    </ul>
  </section>
{/if}
{#if table.copy !== undefined && table.change !== "added"}
  <section class="jb-part" aria-labelledby="pc-columns">
    <h2 id="pc-columns">{m.columns()}</h2>
    {#if table.columns.length > 0}
      <ul class="k-list" aria-labelledby="pc-columns">
        {#each table.columns as c (c.name)}<ListRow name={c.name} line={columnLine(c)} end={columnTypes(c)} />{/each}
      </ul>
      <p class="jb-quiet">{m.otherColumns()}</p>
    {:else}
      <p>{m.noColumns()}</p>
    {/if}
  </section>
{/if}
