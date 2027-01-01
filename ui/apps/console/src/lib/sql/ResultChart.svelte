<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The chart of a result, loaded when its tab first opens: the dashboards' line or bars over the rows the page
     holds, with the two columns to choose. -->
<script lang="ts">
  import "#lib/dashboards/dashboards.css";
  import BarChart from "#lib/dashboards/BarChart.svelte";
  import LineChart from "#lib/dashboards/LineChart.svelte";
  import type { Rows } from "#lib/dashboards/rows.ts";
  import * as m from "#lib/i18n/gen/sql.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { names, resultChart, valuesFor, type Picked } from "./chart.ts";

  let {
    rows,
    picked = $bindable(),
    chartFirst = false,
  }: {
    rows: Rows;
    picked: Picked;
    /** The two choices stand under the chart. */
    chartFirst?: boolean;
  } = $props();
  const chart = $derived(resultChart(rows, picked));
  const across = $derived(names(rows.columns.filter((c) => valuesFor(rows.columns, c.name).length > 0)));
</script>

{#snippet choices(chart: { x: string; y: string })}
  <div class="sqlx-chart-by">
    <Field label={m.chartAcross()}>
      {#snippet control(at)}
        <span class="k-select-wrap">
          <select
            class="k-select"
            {...at}
            value={chart.x}
            onchange={(e) => (picked = { x: e.currentTarget.value, y: chart.y })}
          >
            {#each across as name (name)}<option value={name}>{name}</option>{/each}
          </select>
          <Icon name="cd" small />
        </span>
      {/snippet}
    </Field>
    <Field label={m.chartUp()}>
      {#snippet control(at)}
        <span class="k-select-wrap">
          <select
            class="k-select"
            {...at}
            value={chart.y}
            onchange={(e) => (picked = { x: chart.x, y: e.currentTarget.value })}
          >
            {#each valuesFor(rows.columns, chart.x) as name (name)}<option value={name}>{name}</option>{/each}
          </select>
          <Icon name="cd" small />
        </span>
      {/snippet}
    </Field>
  </div>
{/snippet}

{#if rows.rows.length === 0}
  <p class="sqlx-note">{m.chartNoRows()}</p>
{:else if !chart}
  <p class="sqlx-note">{m.chartNone()}</p>
{:else}
  <div class="sqlx-chart db-page">
    {#if !chartFirst}{@render choices(chart)}{/if}
    {#if chart.lines}
      <LineChart data={chart.data} title={m.chartTitle({ up: chart.y, across: chart.x })} />
    {:else}
      <BarChart data={chart.data} title={m.chartTitle({ up: chart.y, across: chart.x })} />
    {/if}
    {#if chart.first !== null}
      <p class="db-note">{m.chartFirst({ rows: new Intl.NumberFormat(locale()).format(chart.first) })}</p>
    {/if}
    {#if chartFirst}{@render choices(chart)}{/if}
  </div>
{/if}
