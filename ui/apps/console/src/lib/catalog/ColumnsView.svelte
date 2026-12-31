<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Columns tab: a row for each column with its name, type and comment. A wide table gets a search over all three. -->
<script lang="ts">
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
  /** What is worth knowing beside the type; that a column may be empty is the usual case and is not said. */
  const notes = (c: CatalogColumn) =>
    [c.masked && d.maskedForYou(), c.nullable === false && d.nullsNo()].filter(Boolean).join(", ");
</script>

{#if columns.length === 0}
  <Empty title={d.columnsNone()} body="" icon="db" />
{:else}
  {#if columns.length >= WIDE}
    <div class="find"><FilterRow label={d.colFilters()} bind:search searchLabel={d.colFind()} /></div>
  {/if}
  {#if shown.length === 0}
    <Empty title={d.colNoMatch()} icon="search">
      {#snippet actions()}
        <button class="k-btn" type="button" onclick={() => (search = "")}>{d.colClear()}</button>
      {/snippet}
    </Empty>
  {:else}
    <ul class="k-list cols">
      {#each shown as c (c.name)}
        {@const note = notes(c)}
        <li>
          <b>{c.name}</b>
          <code>{c.type}</code>
          {#if c.comment || note}
            <span class="about">
              {c.comment}
              {#if note}<span class="note">{note}</span>{/if}
            </span>
          {/if}
        </li>
      {/each}
    </ul>
  {/if}
{/if}

<style>
  .find {
    margin-bottom: var(--space-3);
  }
  .cols {
    border-top: 0;
  }
  li {
    display: grid;
    grid-template-columns: 160px 130px minmax(0, 1fr);
    gap: 4px var(--space-3);
    align-items: center;
    min-height: 56px;
    padding: var(--space-3) 0;
    border-bottom: 1px solid var(--border);
  }
  b {
    font-weight: 600;
  }
  b,
  code,
  .about {
    min-width: 0;
    overflow-wrap: anywhere;
  }
  code {
    justify-self: start;
    color: var(--text-2);
  }
  .note {
    color: var(--muted);
  }
  /* A phone: the type stands at the right of the name, what the column holds under both. */
  @container (max-width: 599px) {
    li {
      grid-template-columns: minmax(0, 1fr) fit-content(60%);
    }
    code {
      justify-self: end;
    }
    .about {
      grid-column: 1 / -1;
    }
  }
</style>
