<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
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
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/teams.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { keys } from "#lib/query.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { filterTeams, nameProblem, nameRefusal, type Team, teamsQuery, workspaceRoles } from "#lib/teams/model.ts";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const several = $derived(severalWorkspaces() === true);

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
  }

  function submit() {
    const problem = nameProblem(name);
    nameError = problem ?? "";
    if (problem) return;
    create.mutate(name.trim());
  }
</script>

<svelte:head><title>{m.title()} · {frame.areaOrganization()} · {frame.productName()}</title></svelte:head>
<div class="k-page">
  {#snippet newTeam()}
    <button class="k-btn k-btn--primary" onclick={openForm}><Icon name="plus" />{m.newTeam()}</button>
  {/snippet}
  <PageHead
    title={m.title()}
    help={m.help()}
    lead={list.data ? m.lead({ count: teams.length }) : undefined}
    actions={forbidden ? undefined : newTeam}
  />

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
        <table class="k-grid k-grid--rows">
          <thead>
            <tr>
              <th>{m.colTeam()}</th>
              <th>{m.colPeople()}</th>
              <th>{several ? m.colWorkspaces() : m.role()}</th>
              <th class="wide">{m.colCreated()}</th>
            </tr>
          </thead>
          <tbody>
            {#each shown as t (t.id)}
              <tr>
                <td class="lead">
                  <a href={resolve("/(app)/org/teams/[team]", { team: t.id })}>{t.name}</a>
                </td>
                <td data-label={m.colPeople()}>{t.member_count}</td>
                <td data-label={several ? m.colWorkspaces() : m.role()}>
                  {#if t.workspaces.length > 0}
                    <ul class="p-roles">
                      {#each workspaceRoles(t, several) as w (w.id)}<li>{w.text}</li>{/each}
                    </ul>
                  {/if}
                </td>
                <td class="wide">{date.format(Date.parse(t.created_at))}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  {/if}

  <FormDialog bind:open={formOpen} title={m.formTitle()} action={m.create()} busy={create.isPending} onsubmit={submit}>
    {#snippet notice()}
      {#if refused}
        <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{refused}</div>
      {:else if create.isError}
        <ErrorState error={create.error} title={m.createFailed({ reason: reason(create.error) })} />
      {/if}
    {/snippet}
    <Field label={m.nameLabel()} help={m.nameHelp()} error={nameError}>
      {#snippet control(at)}
        <input class="k-input" {...at} bind:value={name} autocomplete="off" spellcheck="false" />
      {/snippet}
    </Field>
  </FormDialog>
</div>
