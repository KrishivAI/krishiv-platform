<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The result tabs of a finished run: Results (the page's grid, given as a snippet), Chart (of the same rows), Plan (the
     query record's plan nodes, read when the tab first opens: GetQuery shape, section 2.7), Messages (what happened to the
     statement, from the statement itself). The Profile link to the Query page comes with that page's route: a link to it now would
     open a "not found".
     Beside the tabs, "Share results" (`ShareResults.svelte`) opens the dialog that copies the rows for other people.
     The tablist uses a roving tabindex (Arrow keys, Home, End), WAI-ARIA tabs with automatic activation. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import { createQuery } from "@tanstack/svelte-query";
  import type { Rows } from "#lib/dashboards/rows.ts";
  import * as m from "#lib/i18n/gen/sql.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { loadPart } from "#lib/nav.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import type { Picked } from "./chart.ts";
  import SqlError from "./SqlError.svelte";
  import { isTerminal, messageLines, RESULT_TABS, tabAfterKey, type ResultTab, type Statement } from "./model.ts";
  import { planLines } from "./plan.ts";
  import { queryRecordQuery } from "./queries.ts";

  let {
    ws,
    statement,
    truncated,
    oversized,
    rows,
    results,
  }: {
    ws: string;
    statement: Statement;
    truncated: boolean;
    oversized: boolean;
    /** The rows the page holds, for the chart, and their columns, for sharing. */
    rows: Rows;
    results: Snippet;
  } = $props();

  let tab = $state<ResultTab>("results");
  // Kept here, so that the choice is still there after a look at another tab.
  let picked = $state<Picked>({ x: "", y: "" });
  // The plan is read the first time its tab opens, never for a run nobody looks at the plan of.
  let planWanted = $state(false);
  const tabs: Record<ResultTab, HTMLButtonElement | undefined> = $state({
    results: undefined,
    chart: undefined,
    plan: undefined,
    messages: undefined,
  });

  // The record gets its plan when the statement ends; read before that it would stay without one.
  const ended = $derived(isTerminal(statement.state));
  const record = createQuery(() => queryRecordQuery(ws, statement.query_id ?? undefined, planWanted && ended));
  const plan = $derived(record.data?.plan ? planLines(record.data.plan) : []);
  const lines = $derived(messageLines(statement, { truncated, oversized, locale: locale() }));

  const names: Record<ResultTab, () => string> = {
    results: m.tabResults,
    chart: m.tabChart,
    plan: m.tabPlan,
    messages: m.tabMessages,
  };

  function choose(t: ResultTab): void {
    tab = t;
    if (t === "plan") planWanted = true;
  }

  function key(event: KeyboardEvent): void {
    const next = tabAfterKey(tab, event.key);
    if (next === null) return;
    event.preventDefault();
    choose(next);
    tabs[next]?.focus();
  }
</script>

<div class="sqlx-tabs">
  <div class="sqlx-tablist" role="tablist" aria-label={m.tabsLabel()} tabindex="-1" onkeydown={key}>
    {#each RESULT_TABS as t (t)}
      <button
        bind:this={tabs[t]}
        id="sqlx-tab-{t}"
        role="tab"
        class="sqlx-tab"
        aria-selected={tab === t}
        aria-controls={tab === t ? `sqlx-panel-${t}` : undefined}
        tabindex={tab === t ? 0 : -1}
        onclick={() => choose(t)}
      >
        {names[t]()}
      </button>
    {/each}
  </div>
  <!-- Loaded after the results. It is an offer: when its code does not load, the tabs stay as they are. -->
  {#await loadPart(() => import("./ShareResults.svelte")) then { default: ShareResults }}
    <ShareResults {ws} {statement} columns={rows.columns} />
  {:catch}{/await}
</div>

<div id="sqlx-panel-{tab}" class="sqlx-panel" role="tabpanel" aria-labelledby="sqlx-tab-{tab}">
  {#if tab === "results"}
    {@render results()}
  {:else if tab === "chart"}
    <Lazy load={() => import("./ResultChart.svelte")} loading={Loading}>
      {#snippet children(ResultChart)}<ResultChart {rows} bind:picked />{/snippet}
    </Lazy>
  {:else if tab === "plan"}
    {#if !ended}
      <p class="sqlx-note" role="status">{m.planPending()}</p>
    {:else if !statement.query_id}
      <p class="sqlx-note">{m.planNoQuery()}</p>
    {:else if record.error}
      <SqlError error={record.error} onRetry={() => void record.refetch()} />
    {:else if !record.data}
      <p class="sqlx-note" role="status">{m.planLoading()}</p>
    {:else if record.data.plan_pending}
      <p class="sqlx-note" role="status">{m.planPending()}</p>
    {:else if plan.length === 0}
      <p class="sqlx-note">{m.planNone()}</p>
    {:else}
      <ul class="sqlx-plan" aria-label={m.planLabel()}>
        {#each plan as p, i (i)}
          <li class="sqlx-plan-d{Math.min(p.depth, 12)}">
            {p.name}{#if p.repeat}<span class="muted"> {m.planRepeat()}</span>{/if}
          </li>
        {/each}
      </ul>
    {/if}
  {:else}
    <ol class="sqlx-msgs">
      {#each lines as l, i (i)}
        <li>
          {#if l.at}<time class="muted">{l.at}</time>{/if}<span>{l.text}</span>
        </li>
      {/each}
    </ol>
  {/if}
</div>
