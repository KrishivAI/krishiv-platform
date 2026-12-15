<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- Service principals of the organization, `/org/service-principals`: the list with each one's state
     and when it was made; a search by name; New service principal takes a name and opens the new one's page, to make
     its token there. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import "#lib/people/people.css";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/serviceprincipals.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { keys } from "#lib/query.ts";
  import {
    filterByName,
    nameProblem,
    nameRefusal,
    type ServicePrincipal,
    SERVICE_PRINCIPAL_EVENTS,
    servicePrincipalsQuery,
  } from "#lib/serviceprincipals/model.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  const list = createQuery(() => servicePrincipalsQuery());
  const client = useQueryClient();
  const id = $props.id();

  const all = $derived(list.data ?? []);
  let search = $state("");
  const shown = $derived(filterByName(all, search));
  const date = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
  const forbidden = $derived(list.error instanceof ApiError && list.error.status === 403);
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  $effect(() => getLive()?.watch(SERVICE_PRINCIPAL_EVENTS));

  // New: the name only; the page of the one made is where its tokens are.
  let formOpen = $state(false);
  let name = $state("");
  let nameError = $state("");
  let nameInput: HTMLInputElement | undefined = $state();
  const create = createMutation(() => ({
    mutationFn: async (n: string) => body(await api.POST("/api/v1/org/service-principals", { body: { name: n } })),
    onSuccess: async (made: ServicePrincipal) => {
      client.setQueryData(keys.servicePrincipal(made.id), made);
      formOpen = false;
      await goto(resolve("/(app)/org/service-principals/[service_principal]", { service_principal: made.id }));
    },
    onSettled: () => client.invalidateQueries({ queryKey: keys.servicePrincipals() }),
  }));
  const refused = $derived(create.isError ? nameRefusal(create.error, create.variables ?? "") : undefined);

  function openForm() {
    name = "";
    nameError = "";
    create.reset();
    formOpen = true;
    queueMicrotask(() => nameInput?.focus());
  }

  function submit(e: SubmitEvent) {
    e.preventDefault();
    const problem = nameProblem(name);
    nameError = problem ?? "";
    if (problem) {
      nameInput?.focus();
      return;
    }
    create.mutate(name.trim());
  }
</script>

<svelte:head><title>{m.title()} · {frame.areaOrganization()} · {frame.productName()}</title></svelte:head>
<div class="k-page">
  <div class="k-page-head">
    <div>
      <h1>{m.title()}</h1>
      {#if list.data}<p class="sub">{m.intro({ count: all.length })}</p>{/if}
    </div>
    {#if !formOpen && !forbidden}
      <div class="actions">
        <button class="k-btn k-btn--primary" onclick={openForm}><Icon name="plus" />{m.newOne()}</button>
      </div>
    {/if}
  </div>

  {#if formOpen}
    <form class="k-card p-form stack" onsubmit={submit} aria-labelledby="{id}-f" novalidate>
      <h2 id="{id}-f">{m.formTitle()}</h2>
      {#if refused}
        <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{refused}</div>
      {:else if create.isError}
        <ErrorState error={create.error} title={m.createFailed({ reason: reason(create.error) })} />
      {/if}
      <div class="k-field" class:k-field--error={nameError}>
        <label for="{id}-name">{m.nameLabel()}</label>
        <input
          id="{id}-name"
          class="k-input"
          bind:this={nameInput}
          bind:value={name}
          autocomplete="off"
          spellcheck="false"
          aria-invalid={nameError ? "true" : undefined}
          aria-describedby={nameError ? `${id}-name-e ${id}-name-h` : `${id}-name-h`}
        />
        <p class="help" id="{id}-name-h">{m.nameHelp()}</p>
        {#if nameError}<p class="k-field-msg" id="{id}-name-e">{nameError}</p>{/if}
      </div>
      <div class="p-form-actions">
        <button class="k-btn k-btn--primary" disabled={create.isPending}>
          {create.isPending ? m.creating() : m.create()}
        </button>
        <button type="button" class="k-btn" disabled={create.isPending} onclick={() => (formOpen = false)}>
          {m.cancel()}
        </button>
      </div>
    </form>
  {/if}

  {#if list.isPending}
    <Loading lines={4} />
  {:else if forbidden}
    <Empty title={m.forbiddenTitle()} body={m.forbiddenBody()} icon="lock" />
  {:else if list.isError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else if all.length === 0}
    <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="key" />
  {:else}
    <div class="p-filters">
      <div class="p-search">
        <label class="sr-only" for="{id}-q">{m.search()}</label>
        <input
          id="{id}-q"
          class="k-input"
          type="search"
          bind:value={search}
          placeholder={m.searchPlaceholder()}
          autocomplete="off"
          spellcheck="false"
        />
      </div>
    </div>
    {#if shown.length === 0}
      <Empty title={m.noneMatchTitle()} body={m.noneMatchBody()} icon="search" />
    {:else}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listLabel()}>
        <table class="k-grid k-grid--cards">
          <thead>
            <tr>
              <th>{m.colName()}</th>
              <th>{m.colState()}</th>
              <th>{m.colCreated()}</th>
            </tr>
          </thead>
          <tbody>
            {#each shown as s (s.id)}
              <tr>
                <td class="lead" data-label={m.colName()}>
                  <a href={resolve("/(app)/org/service-principals/[service_principal]", { service_principal: s.id })}>
                    {s.name}
                  </a>
                </td>
                <td data-label={m.colState()}>
                  <span class="k-badge {s.deactivated ? 'k-badge--nodot' : 'k-badge--ok'}">
                    {s.deactivated ? m.stateDeactivated() : m.stateActive()}
                  </span>
                </td>
                <td data-label={m.colCreated()}>{date.format(Date.parse(s.created_at))}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  {/if}
</div>
