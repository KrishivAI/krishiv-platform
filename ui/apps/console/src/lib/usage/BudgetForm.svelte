<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The form of a budget: a new one, or a change to `budget`, whose scope and unit are fixed. A change names the
     version it started from; when someone else saved first, the form says so and offers the current values. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { onMount } from "svelte";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { computesQuery } from "#lib/computes/queries.ts";
  import * as m from "#lib/i18n/gen/budgets.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import { teamsQuery } from "#lib/teams/query.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import {
    amountOf,
    type Budget,
    budgetsQuery,
    budgetStatusQuery,
    changeBudget,
    createBudget,
    createOf,
    type Draft,
    draftOf,
    type Field,
    mayStop,
    patchOf,
    problems,
    refusal,
    SCOPES,
    type ScopeKind,
    scopeText,
  } from "./budgets.ts";
  import { usageKeys } from "./keys.ts";

  let { ws, budget, onclose }: { ws: string; budget?: Budget; onclose: () => void } = $props();

  const client = useQueryClient();
  const id = $props.id();
  // svelte-ignore state_referenced_locally
  let base = $state.raw(budget);
  // svelte-ignore state_referenced_locally
  let d = $state(draftOf(budget));
  let wrong = $state<Partial<Record<Field, string>>>({});
  let form: HTMLFormElement | undefined = $state();
  let first: HTMLInputElement | undefined = $state();
  onMount(() => first?.focus());

  const names: Record<ScopeKind, () => string> = {
    workspace: m.scopeWorkspace,
    team: m.scopeTeam,
    compute: m.scopeCompute,
    tag: m.scopeTag,
  };
  // Each list is read only once its scope is chosen.
  const teams = createQuery(() => ({ ...teamsQuery(), enabled: !budget && d.kind === "team" }));
  const computes = createQuery(() => ({ ...computesQuery(ws), enabled: !budget && d.kind === "compute" }));
  const tags = createQuery(() => ({
    queryKey: usageKeys.costTags(),
    queryFn: async () => body(await api.GET("/api/v1/org/cost-tags")),
    enabled: !budget && d.kind === "tag",
  }));
  const stoppable = $derived(mayStop(base ? base.scope.kind : d.kind));
  const status = createQuery(() => ({
    ...budgetStatusQuery(ws, base?.id ?? ""),
    enabled: !!base && stoppable && d.stops,
  }));
  // Ticked on a budget that is used up already, it stops queries from now on: said before it is saved.
  const usedUp = $derived(
    !!base && stoppable && d.stops && (status.data?.spent ?? -1) >= (amountOf(d.amount) ?? Infinity),
  );
  const metered = $derived((computes.data?.items ?? []).filter((c) => c.backend !== "registered" && c.kind !== "job"));
  const tagKeys = $derived([...(tags.data?.keys.map((k) => k.key) ?? []), ...(tags.data?.built_in ?? [])]);
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));
  const listError = $derived(
    d.kind === "team" ? teams.error : d.kind === "compute" ? computes.error : d.kind === "tag" ? tags.error : null,
  );

  const save = createMutation(() => ({
    mutationFn: (sent: Draft) =>
      base ? changeBudget(ws, base.id, base.version, patchOf(sent, base.scope.kind)) : createBudget(ws, createOf(sent)),
    onSuccess: async () => {
      await client.invalidateQueries({ queryKey: usageKeys.budgets(ws) });
      onclose();
    },
  }));
  // The name that was sent: typing another one must not change what was refused.
  const refused = $derived(save.isError ? refusal(save.error, save.variables.name.trim()) : undefined);
  let unread = $state("");

  function submit(e: SubmitEvent) {
    e.preventDefault();
    if (save.isPending) return;
    wrong = problems(d, !base);
    if (Object.keys(wrong).length > 0) {
      queueMicrotask(() => form?.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus());
      return;
    }
    unread = "";
    save.mutate($state.snapshot(d));
  }

  async function reload() {
    unread = "";
    let now: Budget | undefined;
    try {
      now = (await client.fetchQuery({ ...budgetsQuery(ws), staleTime: 0 })).find((b) => b.id === base?.id);
    } catch (e) {
      unread = m.loadFailed({ reason: reason(e) });
      return;
    }
    if (!now) return onclose();
    base = now;
    d = draftOf(now);
    wrong = {};
    save.reset();
    first?.focus();
  }
</script>

{#snippet problem(field: Field)}
  {#if wrong[field]}<p class="k-field-msg" id="{id}-{field}-e">{wrong[field]}</p>{/if}
{/snippet}

<form class="k-panel bu-form k-measure" bind:this={form} onsubmit={submit} aria-labelledby="{id}-f" novalidate>
  <h2 id="{id}-f">{base ? m.editTitle({ name: base.name }) : m.newBudget()}</h2>
  {#if refused}
    <div class="k-callout k-callout--warn" role="alert">
      <Icon name="warn" />
      <div>
        <p>{refused.text}</p>
        {#if unread}<p>{unread}</p>{/if}
        {#if refused.stale}<button type="button" class="k-btn" onclick={reload}>{m.loadCurrent()}</button>{/if}
      </div>
    </div>
  {:else if save.isError}
    <ErrorState error={save.error} title={m.saveFailed()} />
  {/if}

  <div class={["k-field", wrong.name && "k-field--error"]}>
    <label for="{id}-name">{m.name()}</label>
    <input
      id="{id}-name"
      class="k-input"
      bind:this={first}
      bind:value={d.name}
      autocomplete="off"
      aria-invalid={wrong.name ? "true" : undefined}
      aria-describedby={wrong.name ? `${id}-name-e` : undefined}
    />
    {@render problem("name")}
  </div>

  {#if base}
    <p class="bu-quiet">{scopeText(base)}</p>
  {:else}
    <div class="k-field">
      <label for="{id}-kind">{m.scope()}</label>
      <span class="k-select-wrap">
        <select id="{id}-kind" class="k-select" bind:value={d.kind} aria-describedby="{id}-kind-h">
          {#each SCOPES as k (k)}<option value={k}>{names[k]()}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
      <p class="help" id="{id}-kind-h">{m.scopeHelp()}</p>
    </div>
    {#if listError}
      <p class="k-field-msg" role="alert">{m.listFailed({ reason: reason(listError) })}</p>
    {/if}
    {#if d.kind === "team"}
      <div class={["k-field", wrong.scope && "k-field--error"]}>
        <label for="{id}-team">{m.team()}</label>
        <span class="k-select-wrap">
          <select
            id="{id}-team"
            class="k-select"
            bind:value={d.team}
            aria-invalid={wrong.scope ? "true" : undefined}
            aria-describedby={wrong.scope ? `${id}-scope-e` : undefined}
          >
            <option value="">{m.choose()}</option>
            {#each teams.data ?? [] as t (t.id)}<option value={t.id}>{t.name}</option>{/each}
          </select>
          <Icon name="cd" small />
        </span>
        {@render problem("scope")}
      </div>
    {:else if d.kind === "compute"}
      <div class={["k-field", wrong.scope && "k-field--error"]}>
        <label for="{id}-compute">{m.compute()}</label>
        <span class="k-select-wrap">
          <select
            id="{id}-compute"
            class="k-select"
            bind:value={d.compute}
            aria-invalid={wrong.scope ? "true" : undefined}
            aria-describedby={wrong.scope ? `${id}-scope-e ${id}-compute-h` : `${id}-compute-h`}
          >
            <option value="">{m.choose()}</option>
            {#each metered as c (c.id)}<option value={c.id}>{c.name}</option>{/each}
          </select>
          <Icon name="cd" small />
        </span>
        <p class="help" id="{id}-compute-h">{m.computeHelp()}</p>
        {@render problem("scope")}
      </div>
    {:else if d.kind === "tag"}
      <div class={["k-field", wrong.scope && "k-field--error"]}>
        <label for="{id}-key">{m.tagKey()}</label>
        <span class="k-select-wrap">
          <select
            id="{id}-key"
            class="k-select"
            bind:value={d.tagKey}
            aria-invalid={wrong.scope && !d.tagKey ? "true" : undefined}
            aria-describedby={wrong.scope ? `${id}-scope-e` : undefined}
          >
            <option value="">{m.choose()}</option>
            {#each tagKeys as k (k)}<option value={k}>{k}</option>{/each}
          </select>
          <Icon name="cd" small />
        </span>
      </div>
      <div class={["k-field", wrong.scope && "k-field--error"]}>
        <label for="{id}-value">{m.tagValue()}</label>
        <input
          id="{id}-value"
          class="k-input"
          bind:value={d.tagValue}
          autocomplete="off"
          spellcheck="false"
          aria-invalid={wrong.scope && !d.tagValue.trim() ? "true" : undefined}
          aria-describedby={wrong.scope ? `${id}-scope-e` : undefined}
        />
        {@render problem("scope")}
      </div>
    {/if}
    <div class="k-field">
      <label for="{id}-unit">{m.unit()}</label>
      <span class="k-select-wrap">
        <select
          id="{id}-unit"
          class="k-select"
          bind:value={d.unit}
          aria-describedby={d.unit === "cost" ? `${id}-unit-h` : undefined}
        >
          <option value="core_hours">{m.unitCoreHours()}</option>
          <option value="cost">{m.unitCost()}</option>
        </select>
        <Icon name="cd" small />
      </span>
      {#if d.unit === "cost"}<p class="help" id="{id}-unit-h">{m.unitCostHelp()}</p>{/if}
    </div>
  {/if}

  <div class={["k-field", wrong.amount && "k-field--error"]}>
    <label for="{id}-amount">{m.amount()}</label>
    <input
      id="{id}-amount"
      class="k-input"
      inputmode="numeric"
      bind:value={d.amount}
      autocomplete="off"
      aria-invalid={wrong.amount ? "true" : undefined}
      aria-describedby={wrong.amount ? `${id}-amount-e ${id}-amount-h` : `${id}-amount-h`}
    />
    <p class="help" id="{id}-amount-h">{d.unit === "cost" ? m.unitCost() : m.unitCoreHours()}</p>
    {@render problem("amount")}
  </div>
  <div class={["k-field", wrong.thresholds && "k-field--error"]}>
    <label for="{id}-thresholds">{m.thresholds()}</label>
    <input
      id="{id}-thresholds"
      class="k-input"
      bind:value={d.thresholds}
      autocomplete="off"
      aria-invalid={wrong.thresholds ? "true" : undefined}
      aria-describedby={wrong.thresholds ? `${id}-thresholds-e ${id}-thresholds-h` : `${id}-thresholds-h`}
    />
    <p class="help" id="{id}-thresholds-h">{m.thresholdsHelp()}</p>
    {@render problem("thresholds")}
  </div>
  <label class="k-check"><input type="checkbox" bind:checked={d.forecast} /> {m.forecast()}</label>
  <label class="k-check"><input type="checkbox" bind:checked={d.anomaly} /> {m.anomaly()}</label>
  {#if stoppable}
    <label class="k-check">
      <input type="checkbox" bind:checked={d.stops} aria-describedby="{id}-stops-h" />
      {m.stops()}
    </label>
    <p class="help" id="{id}-stops-h">{m.stopsHelp()}</p>
    {#if usedUp}
      <div class="k-callout k-callout--warn" role="alert">
        <Icon name="warn" />
        <div><p>{m.stopsNow()}</p></div>
      </div>
    {/if}
  {/if}

  <div class="bu-acts">
    <button class="k-btn k-btn--primary" disabled={save.isPending}>
      {#if base}{save.isPending ? m.saving() : m.save()}{:else}{save.isPending ? m.creating() : m.create()}{/if}
    </button>
    <button type="button" class="k-btn" disabled={save.isPending} onclick={onclose}>{m.cancel()}</button>
  </div>
</form>
