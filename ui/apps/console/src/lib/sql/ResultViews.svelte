<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A result as one of its views: the rows (the page's grid, given as a snippet), the chart of the same rows, the plan
     (`PlanPanel.svelte`, read when it opens) or the messages (what happened to the statement, from the statement
     itself). `ResultActions.svelte`, on the line above, chooses the view. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import type { Rows } from "#lib/dashboards/rows.ts";
  import * as d from "#lib/i18n/gen/downloads.ts";
  import * as m from "#lib/i18n/gen/sql.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import type { Picked } from "./chart.ts";
  import { messageLines, type ResultView, type Statement } from "./model.ts";

  let {
    ws,
    statement,
    view,
    truncated,
    oversized,
    rows,
    results,
  }: {
    ws: string;
    statement: Statement;
    view: ResultView;
    truncated: boolean;
    oversized: boolean;
    /** The rows the page holds, for the chart. */
    rows: Rows;
    results: Snippet;
  } = $props();

  // Kept here, so that the choice is still there after a look at another view.
  let picked = $state<Picked>({ x: "", y: "" });
  const lines = $derived(messageLines(statement, { truncated, oversized, locale: locale() }));
</script>

{#if view === "rows"}
  {@render results()}
{:else if view === "chart"}
  <section class="sqlx-panel" aria-label={m.tabChart()}>
    <Lazy load={() => import("./ResultChart.svelte")} loading={Loading}>
      {#snippet children(ResultChart)}<ResultChart {rows} bind:picked />{/snippet}
    </Lazy>
  </section>
{:else if view === "plan"}
  <section class="sqlx-panel" aria-label={m.tabPlan()}>
    <Lazy load={() => import("./PlanPanel.svelte")}>
      {#snippet children(PlanPanel)}<PlanPanel {ws} {statement} />{/snippet}
    </Lazy>
  </section>
{:else}
  <section class="sqlx-panel" aria-label={m.tabMessages()}>
    <ol class="sqlx-msgs">
      {#each lines as l, i (i)}
        <li>
          {#if l.at}<time class="muted">{l.at}</time>{/if}<span>{l.text}</span>
        </li>
      {/each}
      {#if statement.state === "succeeded" && rows.columns.length > 0}<li><span>{d.downloadKept()}</span></li>{/if}
    </ol>
  </section>
{/if}
