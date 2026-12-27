<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The result tabs of a finished run: Results (the page's grid, given as a snippet), Plan (the
     query record's plan nodes, read when the tab first opens: GetQuery shape, section 2.7), Messages (what happened to the
     statement, from the statement itself). The Profile link to the Query page comes with that page's route: a link to it now would
     open a "not found".
     Beside the tabs, "Share results" opens the dialog that copies the rows for other people; it is loaded when it opens.
     The tablist uses a roving tabindex (Arrow keys, Home, End), WAI-ARIA tabs with automatic activation. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import { createQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/sql.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import SqlError from "./SqlError.svelte";
  import {
    isTerminal,
    messageLines,
    planLines,
    RESULT_TABS,
    tabAfterKey,
    type ResultColumn,
    type ResultTab,
    type Statement,
  } from "./model.ts";
  import { queryRecordQuery } from "./queries.ts";

  let {
    ws,
    statement,
    columns,
    truncated,
    oversized,
    results,
  }: {
    ws: string;
    statement: Statement;
    columns: ResultColumn[];
    truncated: boolean;
    oversized: boolean;
    results: Snippet;
  } = $props();

  let tab = $state<ResultTab>("results");
  // The plan is read the first time its tab opens, never for a run nobody looks at the plan of.
  let planWanted = $state(false);
  const tabs: Record<ResultTab, HTMLButtonElement | undefined> = $state({
    results: undefined,
    plan: undefined,
    messages: undefined,
  });

  // The record gets its plan when the statement ends; read before that it would stay without one.
  const ended = $derived(isTerminal(statement.state));
  const record = createQuery(() => queryRecordQuery(ws, statement.query_id ?? undefined, planWanted && ended));
  const plan = $derived(record.data?.plan ? planLines(record.data.plan) : []);
  const lines = $derived(messageLines(statement, { truncated, oversized, locale: locale() }));

  // A command has no rows to share.
  const shareable = $derived(
    statement.state === "succeeded" && statement.statement_kind !== "command" && columns.length > 0,
  );
  const shareDialog = () => import("#lib/share/ResultShareDialog.svelte");
  // The statement whose rows the dialog names: a new run does not change it under the reader's hands.
  let sharing = $state.raw<{ statement: Statement; columns: ResultColumn[] }>();
  let shareButton: HTMLButtonElement | undefined = $state();
  function shareClosed(): void {
    sharing = undefined;
    shareButton?.focus();
  }

  const names: Record<ResultTab, () => string> = {
    results: m.tabResults,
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
  {#if shareable}
    <button
      type="button"
      class="k-btn k-btn--sm sqlx-share"
      aria-haspopup="dialog"
      bind:this={shareButton}
      onclick={() => (sharing = { statement, columns })}
    >
      {m.shareResults()}
    </button>
  {/if}
</div>
{#if sharing}
  {@const it = sharing}
  <Lazy load={shareDialog}>
    {#snippet children(ResultShareDialog)}
      <ResultShareDialog {ws} statement={it.statement} columns={it.columns} onclose={shareClosed} />
    {/snippet}
  </Lazy>
{/if}

<div id="sqlx-panel-{tab}" class="sqlx-panel" role="tabpanel" aria-labelledby="sqlx-tab-{tab}">
  {#if tab === "results"}
    {@render results()}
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

<style>
  .sqlx-share {
    margin-inline-start: auto;
    margin-block-end: var(--space-1);
  }
</style>
