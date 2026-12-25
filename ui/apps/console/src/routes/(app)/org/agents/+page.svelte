<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Agents of the organization: who answers for each, what it is for and whether it runs. Making one needs an owner
     and a purpose; its page then makes its credentials. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { onDestroy } from "svelte";
  import {
    type Agent,
    AGENT_EVENTS,
    type AgentOwner,
    agentsQuery,
    filterAgents,
    isNameTaken,
    nameProblem,
    ownerName,
    ownerOf,
    purposeProblem,
    refusalText,
    softwareProblem,
    type StateFilter,
    STATES,
    stateTone,
    stateWord,
  } from "#lib/agents/model.ts";
  import OwnerField from "#lib/agents/OwnerField.svelte";
  import TextField from "#lib/agents/TextField.svelte";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import * as m from "#lib/i18n/gen/agents.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import "#lib/people/people.css";
  import { keys } from "#lib/query.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const list = createQuery(() => agentsQuery());
  const client = useQueryClient();
  const id = $props.id();

  $effect(() => getLive()?.watch([...AGENT_EVENTS]));

  const forbidden = $derived(list.error instanceof ApiError && list.error.status === 403);
  const date = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));

  let search = $state("");
  let chosen = $state<StateFilter>("all");
  const found = $derived(filterAgents(list.data ?? [], search, "all"));
  const shown = $derived(filterAgents(list.data ?? [], search, chosen));
  const filterWord = (f: StateFilter) =>
    f === "all" ? m.stateAll() : f === "active" ? m.stateActive() : m.stateSuspended();

  let formOpen = $state(false);
  let name = $state("");
  let owner = $state("");
  let purpose = $state("");
  let software = $state("");
  let wrong = $state({ name: "", owner: "", purpose: "", software: "" });

  // A create can end after the person went to another page: it does not take them away from there.
  let left = false;
  onDestroy(() => (left = true));

  type Draft = { name: string; owner: AgentOwner; purpose: string; software?: string };
  const create = createMutation(() => ({
    mutationFn: async (draft: Draft) => body(await api.POST("/api/v1/org/agents", { body: draft })),
    onSuccess: async (made: Agent) => {
      client.setQueryData(keys.agent(made.id), made);
      if (left) return;
      formOpen = false;
      await goto(resolve("/(app)/org/agents/[agent]", { agent: made.id }));
    },
    onSettled: () => client.invalidateQueries({ queryKey: keys.agents() }),
  }));

  function openForm() {
    name = owner = purpose = software = "";
    wrong = { name: "", owner: "", purpose: "", software: "" };
    create.reset();
    formOpen = true;
  }

  function submit() {
    const by = ownerOf(owner);
    wrong = {
      name: nameProblem(name) ?? "",
      owner: by ? "" : m.ownerRequired(),
      purpose: purposeProblem(purpose) ?? "",
      software: softwareProblem(software) ?? "",
    };
    if (wrong.name || !by || wrong.purpose || wrong.software) return;
    create.mutate({
      name: name.trim(),
      owner: by,
      purpose: purpose.trim(),
      ...(software.trim() ? { software: software.trim() } : {}),
    });
  }
</script>

<svelte:head>
  <title>{m.title()} · {frame.areaOrganization()} · {frame.productName()}</title>
</svelte:head>

{#snippet newAgent()}
  <button class="k-btn k-btn--primary" onclick={openForm}><Icon name="plus" />{m.newOne()}</button>
{/snippet}

<div class="k-page">
  <PageHead
    title={m.title()}
    lead={list.data ? m.intro({ count: list.data.length }) : undefined}
    actions={forbidden ? undefined : newAgent}
  />

  {#if list.isPending}
    <Loading lines={4} />
  {:else if forbidden}
    <Empty title={m.forbiddenTitle()} body={m.forbiddenBody()} icon="lock" heading={2} />
  {:else if list.isError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {/if}
  {#if list.data && !forbidden}
    {#if list.data.length === 0}
      <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="cpu" heading={2} />
    {:else}
      <div class="p-filters">
        <div class="p-chips" role="group" aria-label={m.stateLabel()}>
          {#each STATES as f (f)}
            <button class="k-chip" aria-pressed={chosen === f} onclick={() => (chosen = f)}>
              {filterWord(f)}
              <span class="v">{f === "all" ? found.length : found.filter((a) => a.state === f).length}</span>
            </button>
          {/each}
        </div>
        <div class="p-search">
          <label class="sr-only" for="{id}-q">{m.search()}</label>
          <input id="{id}-q" class="k-input" type="search" bind:value={search} placeholder={m.searchPlaceholder()} />
        </div>
      </div>
      {#if shown.length === 0}
        <Empty title={m.noneMatch()} body={m.noneMatchBody()} icon="search" heading={2}>
          {#snippet actions()}
            <button
              class="k-btn"
              onclick={() => {
                search = "";
                chosen = "all";
              }}
            >
              {m.clearFilters()}
            </button>
          {/snippet}
        </Empty>
      {:else}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listLabel()}>
          <table class="k-grid k-grid--cards">
            <thead>
              <tr>
                <th>{m.colName()}</th>
                <th>{m.colOwner()}</th>
                <th>{m.colPurpose()}</th>
                <th>{m.colState()}</th>
                <th>{m.colMade()}</th>
              </tr>
            </thead>
            <tbody>
              {#each shown as a (a.id)}
                <tr>
                  <td class="lead" data-label={m.colName()}>
                    <a href={resolve("/(app)/org/agents/[agent]", { agent: a.id })}>{a.name}</a>
                  </td>
                  <td data-label={m.colOwner()}>{ownerName(a)}</td>
                  <td class="a-purpose" data-label={m.colPurpose()}>{a.purpose}</td>
                  <td data-label={m.colState()}>
                    <span class="k-badge k-badge--{stateTone(a.state)}">{stateWord(a.state)}</span>
                  </td>
                  <td data-label={m.colMade()}>{date.format(Date.parse(a.created_at))}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    {/if}
  {/if}
</div>

<FormDialog
  bind:open={formOpen}
  title={m.newOne()}
  action={create.isPending ? m.creating() : m.create()}
  busy={create.isPending}
  onsubmit={submit}
>
  {#snippet notice()}
    {#if isNameTaken(create.error)}
      <div class="k-callout k-callout--warn" role="alert">
        <Icon name="warn" />{m.nameTaken({ name: create.variables?.name ?? "" })}
      </div>
    {:else if create.isError}
      <ErrorState error={create.error} title={m.createFailed({ reason: refusalText(create.error) })} />
    {/if}
  {/snippet}
  <TextField bind:value={name} label={m.nameLabel()} help={m.nameHelp()} error={wrong.name} />
  <!-- Mounted with the open form: it reads the people and the teams. -->
  {#if formOpen}<OwnerField bind:value={owner} help={m.ownerHelp()} error={wrong.owner} />{/if}
  <TextField bind:value={purpose} label={m.purposeLabel()} help={m.purposeHelp()} error={wrong.purpose} />
  <TextField bind:value={software} label={m.softwareLabel()} help={m.softwareHelp()} error={wrong.software} />
  <p class="help">{m.createNote()}</p>
</FormDialog>

<style>
  /* A purpose may be 500 characters: it wraps rather than widening the table. */
  .k-grid td.a-purpose {
    white-space: normal;
    overflow-wrap: anywhere;
    min-width: 12rem;
  }
  .k-grid td.a-purpose::before {
    flex-shrink: 0;
  }
</style>
