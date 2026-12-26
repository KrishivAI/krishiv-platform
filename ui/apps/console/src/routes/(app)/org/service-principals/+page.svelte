<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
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
  import TextField from "#lib/agents/TextField.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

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
  }

  function submit() {
    const problem = nameProblem(name);
    nameError = problem ?? "";
    if (!problem) create.mutate(name.trim());
  }
</script>

<svelte:head><title>{m.title()} · {frame.areaOrganization()} · {frame.productName()}</title></svelte:head>
<div class="k-page">
  <PageHead title={m.title()} lead={list.data ? m.intro({ count: all.length }) : undefined}>
    {#snippet actions()}
      {#if !forbidden}
        <button class="k-btn k-btn--primary" onclick={openForm}><Icon name="plus" />{m.newOne()}</button>
      {/if}
    {/snippet}
  </PageHead>

  {#if list.isPending}
    <Loading lines={4} />
  {:else if forbidden}
    <Empty heading={2} title={m.forbiddenTitle()} body={m.forbiddenBody()} icon="lock" />
  {:else if list.isError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else if all.length === 0}
    <Empty heading={2} title={m.emptyTitle()} body={m.emptyBody()} icon="key" />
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
      <Empty heading={2} title={m.noneMatchTitle()} body={m.noneMatchBody()} icon="search" />
    {:else}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listLabel()}>
        <table class="k-grid k-grid--rows">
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
                <td class="lead">
                  <a href={resolve("/(app)/org/service-principals/[service_principal]", { service_principal: s.id })}>
                    {s.name}
                  </a>
                </td>
                <td class="state">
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

  <FormDialog
    bind:open={formOpen}
    title={m.formTitle()}
    action={create.isPending ? m.creating() : m.create()}
    busy={create.isPending}
    onsubmit={submit}
  >
    {#snippet notice()}
      {#if refused}
        <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{refused}</div>
      {:else if create.isError}
        <ErrorState error={create.error} title={m.createFailed({ reason: reason(create.error) })} />
      {/if}
    {/snippet}
    <TextField bind:value={name} label={m.nameLabel()} help={m.nameHelp()} error={nameError} />
  </FormDialog>
</div>
