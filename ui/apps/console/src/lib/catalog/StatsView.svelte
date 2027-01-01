<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Under a table's commits: the row count after each of them. How many rows and bytes there are now, and when that
     changed last, is in the page's head. -->
<script lang="ts">
  import "#lib/dashboards/dashboards.css";
  import LineChart from "#lib/dashboards/LineChart.svelte";
  import * as m from "#lib/i18n/gen/tablestats.ts";
  import { timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { rowsChart, type StatsItem } from "./tablestats.ts";

  let {
    items,
  }: {
    /** Newest first; at least one. */
    items: StatsItem[];
  } = $props();

  const data = $derived(rowsChart(items, m.rows(), timeZone()));
  const known = $derived(data.series[0]?.values.filter((v) => v !== null).length ?? 0);
</script>

{#if known > 0 && items.length > 1}
  <h2>{m.chart()}</h2>
  <div class="t-chart"><LineChart {data} title={m.chart()} /></div>
  {#if known < items.length}<p class="t-note">{m.chartGaps()}</p>{/if}
{/if}

<style>
  h2 {
    margin: 0 0 var(--space-3);
    font: var(--t-section);
  }
  .t-chart {
    display: flex;
    flex-direction: column;
    height: 180px;
  }
  .t-note {
    margin: var(--space-2) 0 0;
    color: var(--text-2);
    font-size: 13px;
  }
</style>
