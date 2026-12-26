<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Columns tab. A wide table gets a search over names, types and comments. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as d from "#lib/i18n/gen/object.ts";
  import Empty from "#lib/states/Empty.svelte";
  import FilterRow from "#lib/ui/FilterRow.svelte";
  import { columnsMatching } from "./columns.ts";
  import type { CatalogColumn } from "./objects.ts";

  let { columns }: { columns: CatalogColumn[] } = $props();

  /** Fewer columns than this are read at a glance. */
  const WIDE = 12;
  let search = $state("");
  const shown = $derived(columnsMatching(columns, search));
</script>

{#if columns.length === 0}
  <Empty title={d.columnsNone()} body="" icon="db" />
{:else}
  <div class="cols">
    {#if columns.length >= WIDE}<FilterRow label={d.colFilters()} bind:search searchLabel={d.colFind()} />{/if}
    {#if shown.length === 0}
      <Empty title={d.colNoMatch()} icon="search">
        {#snippet actions()}
          <button class="k-btn" type="button" onclick={() => (search = "")}>{d.colClear()}</button>
        {/snippet}
      </Empty>
    {:else}
      <div class="k-grid-wrap">
        <table class="k-grid k-grid--cards">
          <thead>
            <tr><th>{m.colName()}</th><th>{m.colType()}</th><th>{d.colNulls()}</th><th>{d.colComment()}</th></tr>
          </thead>
          <tbody>
            {#each shown as c (c.name)}
              <tr>
                <td class="lead">
                  {c.name}{#if c.masked}<span class="k-badge k-badge--warn masked">{d.maskedForYou()}</span>{/if}
                </td>
                <td data-label={m.colType()}><code>{c.type}</code></td>
                <td data-label={d.colNulls()}>{c.nullable === false ? d.nullsNo() : d.nullsYes()}</td>
                <td data-label={d.colComment()}>{c.comment ?? ""}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  </div>
{/if}

<style>
  .cols {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--space-3);
  }
  .masked {
    margin-left: var(--space-2);
  }
</style>
