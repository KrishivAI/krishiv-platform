<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Budgets of a workspace, `/w/{ws}/usage/budgets`: a table with how the month of each stands. A budget alerts
     and stops nothing, and the page says so. An admin sees all of them and may change them, others see those of their
     teams; the server decides, and its report of the caller's rights says which controls are there. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/budgets.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import BudgetRow from "#lib/usage/BudgetRow.svelte";
  import BudgetForm from "#lib/usage/BudgetForm.svelte";
  import "#lib/usage/budgets.css";
  import "#lib/usage/usage.css";
  import { budgetsQuery } from "#lib/usage/budgets.ts";

  const PAGE = 20;
  const ws = $derived(page.params.ws ?? "");
  const budgets = createQuery(() => budgetsQuery(ws));
  const caps = createQuery(() => capabilitiesQuery(ws));
  // New, Edit and Delete stand on one right, the one that creates a budget.
  const canChange = $derived(caps.data?.create.includes("budget") ?? false);
  // Every row reads its status, so a long list is shown a part at a time.
  let shown = $state(PAGE);
  let making = $state(false);
  let newButton: HTMLButtonElement | undefined = $state();
  const hidden = $derived(
    budgets.error instanceof ApiError && (budgets.error.status === 403 || budgets.error.status === 404),
  );

  async function closeForm() {
    making = false;
    await tick();
    newButton?.focus();
  }
</script>

<svelte:head><title>{m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <div class="k-page-head">
    <div>
      <h1>{m.title()}</h1>
      <p class="sub">{m.intro()}</p>
    </div>
    <div class="actions">
      <a class="k-btn" href={resolve("/(app)/w/[ws]/usage", { ws })}>{m.usage()}</a>
      <details class="k-help">
        <summary aria-label={m.helpLabel()}><Icon name="info" small /></summary>
        <p>{m.help()}</p>
      </details>
      {#if canChange && !hidden}
        <button
          type="button"
          class="k-btn k-btn--primary"
          bind:this={newButton}
          disabled={making}
          onclick={() => (making = true)}
        >
          <Icon name="plus" />{m.newBudget()}
        </button>
      {/if}
    </div>
  </div>

  {#if making}<BudgetForm {ws} onclose={closeForm} />{/if}

  {#if budgets.isPending}
    <Loading lines={6} />
  {:else if hidden}
    <Empty title={m.goneTitle()} body={m.goneBody()} icon="lock" />
  {:else if !budgets.data}
    <ErrorState read error={budgets.error} onRetry={() => budgets.refetch()} />
  {:else}
    <!-- The list read before stays when a later read fails, so a form open in it keeps what was typed. -->
    {#if budgets.isError}<ErrorState read error={budgets.error} onRetry={() => budgets.refetch()} />{/if}
    {#if budgets.data.length === 0}
      {#if !making && !budgets.isError}
        <Empty title={m.emptyTitle()} body={canChange ? m.emptyBody() : m.emptyMember()} icon="usage" />
      {/if}
    {:else}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap bu-wrap" tabindex="0" role="region" aria-label={m.listLabel()}>
        <table class="k-grid k-grid--cards bu-grid">
          <thead>
            <tr>
              <th>{m.name()}</th>
              <th>{m.used()}</th>
              <th>{m.forecastColumn()}</th>
              <th>{m.state()}</th>
              {#if canChange}<th><span class="sr-only">{m.actions()}</span></th>{/if}
            </tr>
          </thead>
          {#each budgets.data.slice(0, shown) as b (b.id)}
            <BudgetRow {ws} budget={b} {canChange} ondeleted={() => newButton?.focus()} />
          {/each}
        </table>
      </div>
      {#if budgets.data.length > shown}
        <button type="button" class="k-btn" onclick={() => (shown += PAGE)}>{m.more()}</button>
      {/if}
    {/if}
  {/if}
</div>
