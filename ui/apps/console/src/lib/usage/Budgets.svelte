<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The budgets under the use they count: one row each, and "New budget" for who may make one. A caller who may see no
     budgets sees no part for them. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/budgets.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import HelpTip from "#lib/ui/HelpTip.svelte";
  import { budgetsQuery } from "./budget-queries.ts";
  import BudgetLine from "./BudgetLine.svelte";

  /** Each row reads how its budget stands, so a long list comes in parts. */
  const PAGE = 20;
  let { ws, cost }: { ws: string; cost: boolean } = $props();

  const budgets = createQuery(() => budgetsQuery(ws));
  const caps = createQuery(() => capabilitiesQuery(ws));
  const mayMake = $derived(caps.data?.create.includes("budget") ?? false);
  const hidden = $derived(budgets.error instanceof ApiError && [403, 404].includes(budgets.error.status));
  const budgetWindow = () => import("./BudgetWindow.svelte");
  let making = $state(false);
  let pages = $state(1);
  const shown = $derived((budgets.data ?? []).slice(0, PAGE * pages));
  const id = $props.id();
</script>

{#if !hidden}
  <section class="k-part" aria-labelledby={id}>
    <div class="k-part-head">
      <div class="head">
        <h2 {id}>{m.title()}</h2>
        <HelpTip topic={m.title()} help={m.help()} />
      </div>
      {#if mayMake}
        <button type="button" class="k-btn k-btn--ghost" onclick={() => (making = true)}>{m.newBudget()}</button>
      {/if}
    </div>
    {#if budgets.isLoadingError}
      <ErrorState read error={budgets.error} onRetry={() => budgets.refetch()} />
    {:else if !budgets.data}
      <Loading lines={2} />
    {:else if budgets.data.length === 0}
      <p class="muted">{mayMake ? m.emptyAdmin() : m.emptyMember()}</p>
    {:else}
      <ul class="k-list k-list--facts" aria-labelledby={id}>
        {#each shown as budget (budget.id)}<BudgetLine {ws} {budget} />{/each}
      </ul>
      {#if shown.length < budgets.data.length}
        <button type="button" class="k-btn k-btn--ghost more" onclick={() => (pages += 1)}>{m.more()}</button>
      {/if}
    {/if}
  </section>
{/if}

{#if making}
  <Lazy load={budgetWindow}>
    {#snippet children(BudgetWindow)}<BudgetWindow {ws} {cost} onclose={() => (making = false)} />{/snippet}
  </Lazy>
{/if}

<style>
  .head {
    display: flex;
    align-items: center;
    gap: var(--space-1);
  }
  h2 {
    font: var(--t-section);
  }
  .more {
    margin-top: var(--space-2);
  }
</style>
