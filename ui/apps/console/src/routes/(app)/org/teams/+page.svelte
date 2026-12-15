<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- Teams of the organization, `/org/teams` (wireframe teams.html): the list with
     each team's member count, its workspaces with the role, and when it was made; a search by name; New team takes
     a name and opens the new team's page, to add people there. A team from a directory (SCIM) is not in the open
     edition, so the list has no Source column. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import "#lib/people/people.css";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { PEOPLE_TEAM_EVENTS } from "#lib/people/state.ts";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/teams.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { keys } from "#lib/query.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { filterTeams, nameProblem, nameRefusal, type Team, teamsQuery, workspaceRoles } from "#lib/teams/model.ts";
  import Icon from "#lib/ui/Icon.svelte";

  const list = createQuery(() => teamsQuery());
  $effect(() => getLive()?.watch(PEOPLE_TEAM_EVENTS));
  const client = useQueryClient();
  const id = $props.id();

  const teams = $derived(list.data ?? []);
  let search = $state("");
  const shown = $derived(filterTeams(teams, search));
  const date = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
  const forbidden = $derived(list.error instanceof ApiError && list.error.status === 403);
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  // New team: the name only; the page of the team made is where its people are added.
  let formOpen = $state(false);
  let name = $state("");
  let nameError = $state("");
  let nameInput: HTMLInputElement | undefined = $state();
  const create = createMutation(() => ({
    mutationFn: async (n: string) => body(await api.POST("/api/v1/org/teams", { body: { name: n } })),
    onSuccess: async (made: Team) => {
      client.setQueryData(keys.team(made.id), made);
      formOpen = false;
      await goto(resolve("/(app)/org/teams/[team]", { team: made.id }));
    },
    onSettled: () => client.invalidateQueries({ queryKey: keys.teams() }),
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
      {#if list.data}<p class="sub">{m.intro({ count: teams.length })}</p>{/if}
    </div>
    {#if !formOpen && !forbidden}
      <div class="actions">
        <button class="k-btn k-btn--primary" onclick={openForm}><Icon name="plus" />{m.newTeam()}</button>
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
  {:else if teams.length === 0}
    <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="users" />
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
              <th>{m.colTeam()}</th>
              <th>{m.colPeople()}</th>
              <th>{m.colWorkspaces()}</th>
              <th>{m.colCreated()}</th>
            </tr>
          </thead>
          <tbody>
            {#each shown as t (t.id)}
              <tr>
                <td class="lead" data-label={m.colTeam()}>
                  <a href={resolve("/(app)/org/teams/[team]", { team: t.id })}>{t.name}</a>
                </td>
                <td data-label={m.colPeople()}>{t.member_count}</td>
                <td data-label={m.colWorkspaces()}>
                  {#if t.workspaces.length > 0}
                    <ul class="p-roles">
                      {#each workspaceRoles(t) as w (w)}<li>{w}</li>{/each}
                    </ul>
                  {/if}
                </td>
                <td data-label={m.colCreated()}>{date.format(Date.parse(t.created_at))}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  {/if}
</div>
