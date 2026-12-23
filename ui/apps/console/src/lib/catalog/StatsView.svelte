<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Above a table's commits: when the data last changed, how many rows and bytes there are now, and the row count after
     each commit. A number the commits did not record reads as unknown, with the reason. -->
<script lang="ts">
  import "#lib/dashboards/dashboards.css";
  import LineChart from "#lib/dashboards/LineChart.svelte";
  import { dataBytes } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/tablestats.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { bringsData, rowCount, rowsChart, type StatsItem } from "./tablestats.ts";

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

  const WHY = { missing: m.rowsMissing, deletes: m.rowsDeletes, inconsistent: m.rowsInconsistent };

  const now = $derived(items[0]);
  const lastData = $derived(items.find(bringsData));
  const count = $derived(now && rowCount(now));
  const data = $derived(rowsChart(items, m.rows(), timeZone()));
  const known = $derived(data.series[0]?.values.filter((v) => v !== null).length ?? 0);
</script>

<dl class="t-facts">
  <div>
    <dt>{m.lastData()}</dt>
    <dd>{lastData ? dateText(lastData.committed_at) : more ? m.lastDataOlder() : m.lastDataNone()}</dd>
  </div>
  <div>
    <dt>{m.rows()}</dt>
    <dd>
      {#if count && "rows" in count}{new Intl.NumberFormat(locale()).format(count.rows)}
      {:else if count}{WHY[count.unknown]()}{/if}
    </dd>
  </div>
  <div>
    <dt>{m.size()}</dt>
    <dd>{now?.total_bytes == null ? m.sizeUnknown() : dataBytes(now.total_bytes, locale())}</dd>
  </div>
</dl>
{#if known > 0 && items.length > 1}
  <h3 class="t-title">{m.chart()}</h3>
  <div class="t-chart"><LineChart {data} title={m.chart()} /></div>
  {#if known < items.length}<p class="t-note">{m.chartGaps()}</p>{/if}
{/if}

<style>
  .t-facts {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-3) var(--space-6);
    margin: 0 0 var(--space-4);
  }
  .t-facts > div {
    max-width: 22rem;
  }
  .t-facts dt,
  .t-note {
    color: var(--text-2);
    font-size: 13px;
  }
  .t-facts dd {
    margin: 0;
  }
  .t-title {
    margin: 0 0 var(--space-2);
    font-size: 14px;
  }
  .t-chart {
    display: flex;
    flex-direction: column;
    height: 180px;
  }
  .t-note {
    margin: var(--space-2) 0 0;
  }
</style>
