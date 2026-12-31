<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The teams of the organization, `/org/teams`: one row each with who is in it. New team takes a name and opens the new
     team's page, to add people there. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as tabs from "#lib/i18n/gen/peopletabs.ts";
  import * as words from "#lib/i18n/gen/teams.ts";
  import * as m from "#lib/i18n/gen/teamslist.ts";
  import PeopleTabs from "#lib/people/PeopleTabs.svelte";
  import { PEOPLE_TEAM_EVENTS, peopleQuery } from "#lib/people/state.ts";
  import { keys } from "#lib/query.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { filterTeams, nameProblem, nameRefusal, type Team, teamsQuery } from "#lib/teams/model.ts";
  import FilterRow from "#lib/ui/FilterRow.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  /** A longer list has a field to search it. */
  const LONG = 10;

  const client = useQueryClient();
  const list = createQuery(() => teamsQuery());
  // A team tells how many are in it, a person which teams they are in.
  const people = createQuery(() => peopleQuery());
  $effect(() => getLive()?.watch(PEOPLE_TEAM_EVENTS));

  const teams = $derived(list.data ?? []);
  const forbidden = $derived(list.error instanceof ApiError && list.error.status === 403);
  let search = $state("");
  const long = $derived(teams.length > LONG);
  const shown = $derived(filterTeams(teams, long ? search : ""));
  const namesIn = (team: Team) =>
    (people.data ?? [])
      .filter((p) => p.teams.some((t) => t.id === team.id))
      .map((p) => p.name)
      .sort((a, b) => a.localeCompare(b));

  const forms = () => import("#lib/ui/forms.ts");
  let formOpen = $state(false);
  let formUsed = $state(false);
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
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  function openForm() {
    name = "";
    nameError = "";
    create.reset();
    formUsed = true;
    formOpen = true;
  }
  function submit() {
    const problem = nameProblem(name);
    nameError = problem ?? "";
    if (!problem) create.mutate(name.trim());
  }
</script>

<svelte:head><title>{tabs.teams()} · {frame.areaOrganization()} · {frame.productName()}</title></svelte:head>

{#snippet actions()}
  <button class="k-btn k-btn--primary" onclick={openForm}><Icon name="plus" />{m.newTeam()}</button>
{/snippet}
{#snippet tabrow()}<PeopleTabs side="teams" />{/snippet}

<div class="k-page">
  <PageHead
    title={tabs.people()}
    bar
    actions={forbidden ? undefined : actions}
    tabs={tabrow}
    tabsLabel={tabs.label()}
  />

  {#if list.isPending}
    <Loading lines={4} />
  {:else if forbidden}
    <Empty title={m.forbiddenTitle()} body={m.forbiddenBody()} icon="lock" />
  {:else if list.isLoadingError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else if teams.length === 0}
    <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="users" />
  {:else}
    {#if long}<FilterRow label={m.find()} bind:search searchLabel={m.find()} placeholder={m.findPlaceholder()} />{/if}
    {#if shown.length === 0}
      <Empty title={m.noneMatchTitle()} body={m.noneMatchBody()} icon="search" />
    {:else}
      <ul class={["k-list k-list--facts", !long && "k-list--tabs"]} aria-label={tabs.teams()}>
        {#each shown as team (team.id)}
          {@const names = namesIn(team)}
          {@const count = team.member_count}
          <ListRow
            icon="users"
            name={team.name}
            href={resolve("/(app)/org/teams/[team]", { team: team.id })}
            line={count === 0 ? m.nobody() : names.join(", ")}
            end={count === 0 ? undefined : names.length < count ? m.members({ count }) : m.persons({ count })}
          />
        {/each}
      </ul>
    {/if}
  {/if}
</div>

{#if formUsed}
  <Lazy load={forms}>
    {#snippet children(ui)}
      <ui.FormDialog
        bind:open={formOpen}
        title={m.newTeam()}
        action={m.create()}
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
        <ui.Field label={words.nameLabel()} error={nameError}>
          {#snippet control(at)}
            <input class="k-input" {...at} bind:value={name} autocomplete="off" spellcheck="false" />
          {/snippet}
        </ui.Field>
      </ui.FormDialog>
    {/snippet}
  </Lazy>
{/if}
