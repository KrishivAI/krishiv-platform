<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A panel's rows as a table: a table panel, or the other view of a chart. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/dashboards-panel.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { cellText, isNumeric } from "#lib/sql/cells.ts";
  import type { Rows } from "./rows.ts";

  /** Rows the page draws; the query's own page has the rest. */
  const MOST = 200;
  let { rows, title }: { rows: Rows; title: string } = $props();
  const shown = $derived(rows.rows.slice(0, MOST));
  const numeric = $derived(rows.columns.map((c) => isNumeric(c.type)));
</script>

<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<div class="k-grid-wrap db-table" tabindex="0" role="region" aria-label={m.tableLabel({ title })}>
  <table class="k-grid">
    <thead>
      <tr>
        {#each rows.columns as c, i (i)}<th class={{ num: numeric[i] }}>{c.name}</th>{/each}
      </tr>
    </thead>
    <tbody>
      {#each shown as row, r (r)}
        <tr>
          {#each rows.columns as c, i (i)}
            {@const text = cellText(row[i])}
            <td class={{ num: numeric[i] }} title={c.name}>
              {#if text === null}<span class="nul">NULL</span>{:else}{text}{/if}
            </td>
          {/each}
        </tr>
      {/each}
    </tbody>
  </table>
</div>
{#if rows.more || rows.rows.length > MOST}
  <p class="db-note">{m.firstRows({ shown: new Intl.NumberFormat(locale()).format(shown.length) })}</p>
{/if}
