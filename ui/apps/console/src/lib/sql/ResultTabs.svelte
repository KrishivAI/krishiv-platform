<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The result tabs of a finished run: Results (the page's grid, given as a snippet), Plan (the
     query record's plan nodes: `PlanPanel.svelte`, loaded and read when the tab opens), Messages (what happened to the
     statement, from the statement itself). The Profile link to the Query page comes with that page's route: a link to it now would
     open a "not found".
     The tablist uses a roving tabindex (Arrow keys, Home, End), WAI-ARIA tabs with automatic activation. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import * as m from "#lib/i18n/gen/sql.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import { messageLines, RESULT_TABS, tabAfterKey, type ResultTab, type Statement } from "./model.ts";

  let {
    ws,
    statement,
    truncated,
    oversized,
    results,
  }: { ws: string; statement: Statement; truncated: boolean; oversized: boolean; results: Snippet } = $props();

  let tab = $state<ResultTab>("results");
  const tabs: Record<ResultTab, HTMLButtonElement | undefined> = $state({
    results: undefined,
    plan: undefined,
    messages: undefined,
  });

  const lines = $derived(messageLines(statement, { truncated, oversized, locale: locale() }));

  const names: Record<ResultTab, () => string> = {
    results: m.tabResults,
    plan: m.tabPlan,
    messages: m.tabMessages,
  };

  function choose(t: ResultTab): void {
    tab = t;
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
</div>

<div id="sqlx-panel-{tab}" class="sqlx-panel" role="tabpanel" aria-labelledby="sqlx-tab-{tab}">
  {#if tab === "results"}
    {@render results()}
  {:else if tab === "plan"}
    <Lazy load={() => import("./PlanPanel.svelte")}>
      {#snippet children(PlanPanel)}
        <PlanPanel {ws} {statement} />
      {/snippet}
    </Lazy>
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
