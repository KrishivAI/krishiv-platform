<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A metric view's Definition tab: its measures and dimensions, its source, filter and YAML. A person without READ
     gets the counts alone. A source the person may not see is its name as text, never a link. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/catalog.ts";
  import HelpTip from "#lib/ui/HelpTip.svelte";
  import { fieldCounts, metricDefinition, type MetricField } from "./metricview.ts";
  import { addressOf } from "./address.ts";
  import { nameParts, type CatalogColumn } from "./objects.ts";

  let {
    ws,
    details,
    columns,
  }: { ws: string; details: Record<string, unknown> | undefined; columns: CatalogColumn[] | undefined } = $props();

  const d = $derived(metricDefinition(details, columns));
  const n = $derived(fieldCounts(details));
</script>

{#snippet code(text: string)}
  <pre class="s-text"><code>{text}</code></pre>
{/snippet}

{#snippet link(name: string)}
  <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- addressOf resolves it -->
  <a href={addressOf(ws, ...nameParts(name))}>{name}</a>
{/snippet}

{#snippet fields(id: string, title: string, none: string, rows: MetricField[])}
  <section class="k-panel" class:k-panel--flush={rows.length > 0} aria-labelledby={id}>
    <div class="k-panel-head"><h2 {id}>{title}</h2></div>
    <div class="k-panel-body">
      {#if rows.length === 0}
        <p>{none}</p>
      {:else}
        <div class="k-grid-wrap">
          <table class="k-grid k-grid--rows" aria-labelledby={id}>
            <thead><tr><th>{m.colName()}</th><th>{m.mvExpr()}</th><th>{m.colType()}</th></tr></thead>
            <tbody>
              {#each rows as f (f.name)}
                <tr>
                  <td class="lead">
                    {f.name}{#if f.column}<span class="mv-column">{m.mvColumn({ name: f.column })}</span>{/if}
                  </td>
                  <td><code class="mv-expr">{f.expr}</code></td>
                  <td>
                    {#if f.type}<code>{f.type}</code>{/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </div>
  </section>
{/snippet}

<div class="mv">
  {#if d}
    {@render fields("mv-measures", m.mvMeasures(), m.mvNoMeasures(), d.measures)}
    {@render fields("mv-dimensions", m.mvDimensions(), m.mvNoDimensions(), d.dimensions)}
    {#if d.source}
      {@const source = d.source}
      <section class="k-panel" aria-labelledby="mv-source">
        <div class="k-panel-head">
          <h2 id="mv-source">{m.mvSource()}</h2>
          <HelpTip topic={m.mvSource()} help={m.mvSourceAccess()} />
        </div>
        <div class="k-panel-body">
          {#if source.query}
            {@render code(source.text)}
            {#if source.objects.length > 0}
              <p>{m.mvReadsFrom()}</p>
              <ul>
                {#each source.objects as o (o.id)}<li>{@render link(o.full_name)}</li>{/each}
              </ul>
            {/if}
          {:else}
            {#each source.objects as o (o.id)}
              <p>{@render link(o.full_name)}</p>
            {:else}
              <p>{source.text}</p>
            {/each}
          {/if}
        </div>
      </section>
    {/if}
    {#if d.filter}
      <section class="k-panel" aria-labelledby="mv-filter">
        <div class="k-panel-head"><h2 id="mv-filter">{m.mvFilter()}</h2></div>
        <div class="k-panel-body">{@render code(d.filter)}</div>
      </section>
    {/if}
    {#if d.yaml}
      <details>
        <summary>{m.mvYaml()}</summary>
        {@render code(d.yaml)}
      </details>
    {/if}
  {:else}
    <div class="k-panel">
      <div class="k-panel-body">
        <ul>
          <li>{m.mvMeasureCount({ count: n.measures })}</li>
          <li>{m.mvDimensionCount({ count: n.dimensions })}</li>
        </ul>
        <p>{m.mvNeedsRead()}</p>
      </div>
    </div>
  {/if}
</div>

<style>
  .mv {
    display: grid;
    gap: var(--space-4);
  }
  .mv > :global(*) {
    min-width: 0;
  }
  p,
  ul {
    margin: 0 0 var(--space-2);
    overflow-wrap: anywhere;
  }
  pre {
    margin: 0 0 var(--space-2);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  p:last-child,
  ul:last-child,
  pre:last-child {
    margin-bottom: 0;
  }
  .mv-expr {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .mv-column {
    display: block;
    color: var(--text-2);
    font-weight: 400;
  }
  summary {
    cursor: pointer;
    min-height: 24px;
  }
  @media (pointer: coarse), (max-width: 767px) {
    summary {
      padding-block: var(--space-3);
    }
  }
</style>
