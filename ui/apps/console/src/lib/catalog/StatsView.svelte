<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Above a table's commits: when the data last changed, and the row count after each commit. How many rows and bytes
     there are now is in the page's own facts. -->
<script lang="ts">
  import "#lib/dashboards/dashboards.css";
  import LineChart from "#lib/dashboards/LineChart.svelte";
  import * as m from "#lib/i18n/gen/tablestats.ts";
  import { timeZone } from "#lib/i18n/runtime.svelte.ts";
  import Facts from "#lib/ui/Facts.svelte";
  import { bringsData, rowsChart, type StatsItem } from "./tablestats.ts";

  let {
    items,
    more,
    dateText,
  }: {
    /** Newest first; at least one. */
    items: StatsItem[];
    /** Whether older commits have not been read yet. */
    more: boolean;
    dateText: (iso: string) => string;
  } = $props();

  const lastData = $derived(items.find(bringsData));
  const data = $derived(rowsChart(items, m.rows(), timeZone()));
  const known = $derived(data.series[0]?.values.filter((v) => v !== null).length ?? 0);
</script>

<Facts
  items={[
    {
      label: m.lastData(),
      value: lastData ? dateText(lastData.committed_at) : more ? m.lastDataOlder() : m.lastDataNone(),
    },
  ]}
/>
{#if known > 0 && items.length > 1}
  <section class="k-panel t-panel" aria-labelledby="t-chart">
    <div class="k-panel-head"><h2 id="t-chart">{m.chart()}</h2></div>
    <div class="k-panel-body">
      <div class="t-chart"><LineChart {data} title={m.chart()} /></div>
      {#if known < items.length}<p class="t-note">{m.chartGaps()}</p>{/if}
    </div>
  </section>
{/if}

<style>
  .t-panel {
    margin-top: var(--space-4);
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
