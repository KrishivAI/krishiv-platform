<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- One team, `/org/teams/{team}` (wireframe team.html): its member count,
     workspaces and when it was made; Rename (a merge patch with `If-Match`, a `412` says someone else changed the
     team, a `409` that another team has the name); Delete (asks first, `If-Match`; a team owns nothing, so it asks
     for no new owner); the members, each person linked to their page with their state, Add people (the active and
     invited people not yet in it) and Remove (asks first); the workspaces the team is a member of, with its role.
     Making a team a workspace member is that workspace's access page, not this one. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { tick } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/teams.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import "#lib/people/people.css";
  import { PEOPLE_TEAM_EVENTS, peopleQuery, stateTone, stateWord } from "#lib/people/state.ts";
  import { keys } from "#lib/query.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import {
    addable,
    kindWord,
    type Member,
    membersQuery,
    nameProblem,
    nameRefusal,
    type Team,
    teamQuery,
    workspaceRoles,
  } from "#lib/teams/model.ts";
  import Icon from "#lib/ui/Icon.svelte";

  const teamId = $derived(page.params.team ?? "");
  const one = createQuery(() => teamQuery(teamId));
  $effect(() => getLive()?.watch(PEOPLE_TEAM_EVENTS));
  const members = createQuery(() => membersQuery(teamId));
  // The people list gives a member's state and the people Add offers.
  const people = createQuery(() => peopleQuery());
  const client = useQueryClient();
  const id = $props.id();

  const t = $derived(one.data);
  const missing = $derived(one.error instanceof ApiError && one.error.status === 404);
  const date = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));
  const personById = $derived(new Map((people.data ?? []).map((p) => [p.id, p])));
  const candidates = $derived(addable(people.data ?? [], members.data ?? []));

  let done = $state("");
  // A change of the members touches the team (its count), the member list and a person's row (their teams). The
  // team is the mutation's own, not the page's: the page may show another team by the time it settles.
  const refreshAfterMembers = (team: string) =>
    Promise.all([
      client.invalidateQueries({ queryKey: keys.teamAll() }),
      client.invalidateQueries({ queryKey: keys.teamMembers(team) }),
      client.invalidateQueries({ queryKey: keys.personAll() }),
    ]);

  // Rename: the name only, based on the version read when the form opened (`base`). A 412 reads the team again,
  // says so and bases the typed name, which stays, on that read.
  let renaming = $state(false);
  let base = $state<Team | undefined>();
  let newName = $state("");
  let nameError = $state("");
  let stale = $state(false);
  let nameInput: HTMLInputElement | undefined = $state();
  // Each opening of the form has its own number; a save carries the one it was sent from.
  let opened = 0;
  type Rename = { team: Team; name: string; form: number };
  const rename = createMutation(() => ({
    mutationFn: async ({ team, name }: Rename) =>
      body(
        await api.PATCH("/api/v1/org/teams/{team}", {
          params: { path: { team: team.id }, header: ifMatch(team.version) },
          body: { name },
        }),
      ),
    onMutate: () => {
      stale = false;
      done = "";
    },
    onSuccess: (updated: Team, { form }: Rename) => {
      client.setQueryData(keys.team(updated.id), updated);
      // A form opened again on this holder while the save was in flight saves on top of it, not of the read before.
      if (base?.id === updated.id) base = updated;
      // Another holder's page now (same route, no remount), or this form was closed and opened again while the
      // save was in flight: the answer closes only the form that sent it, and speaks only on its subject's page.
      if (teamId !== updated.id) return;
      if (form === opened) renaming = false;
      done = m.renamed({ name: updated.name });
    },
    onError: async (error: unknown, { team }: Rename) => {
      if (!(error instanceof ApiError && error.status === 412) || teamId !== team.id) return;
      stale = true;
      try {
        const fresh = await client.fetchQuery({ ...teamQuery(team.id), staleTime: 0 });
        if (base?.id === fresh.id) base = fresh;
      } catch {
        // Not read again: the next save sends the old version and is refused the same way.
      }
    },
    onSettled: () =>
      Promise.all([
        client.invalidateQueries({ queryKey: keys.teamAll() }),
        client.invalidateQueries({ queryKey: keys.personAll() }),
      ]),
  }));

  // Another team's page (same route, no remount): a rename draft never carries over to it.
  $effect(() => {
    if (base !== undefined && base.id !== teamId) {
      renaming = false;
      newName = "";
      base = undefined;
    }
  });
  const renameRefused = $derived(rename.isError ? nameRefusal(rename.error, rename.variables?.name ?? "") : undefined);

  async function openRename() {
    if (!t) return;
    base = t;
    newName = t.name;
    nameError = "";
    stale = false;
    rename.reset();
    opened += 1;
    renaming = true;
    await tick();
    nameInput?.select();
  }

  function submitRename(e: SubmitEvent) {
    e.preventDefault();
    const from = base;
    if (!from) return;
    const problem = nameProblem(newName);
    nameError = problem ?? "";
    if (problem) {
      nameInput?.focus();
      return;
    }
    if (newName.trim() === from.name) {
      renaming = false;
      return;
    }
    rename.mutate({ team: from, name: newName.trim(), form: opened });
  }

  // Delete asks once; a 412 (changed since read) says so and reads the team again.
  let deleteOpen = $state(false);
  let deleteStale = $state(false);
  const remove = createMutation(() => ({
    mutationFn: async (team: Team) => {
      await api.DELETE("/api/v1/org/teams/{team}", {
        params: { path: { team: team.id }, header: ifMatch(team.version) },
      });
    },
    onMutate: () => {
      deleteStale = false;
      done = "";
    },
    onSuccess: async (_: void, team: Team) => {
      deleteOpen = false;
      client.removeQueries({ queryKey: keys.team(team.id) });
      // Back to the list only from the deleted team's own page, not from another one opened meanwhile.
      if (teamId === team.id) await goto(resolve("/(app)/org/teams"));
    },
    onError: (error: unknown) => {
      deleteOpen = false;
      if (error instanceof ApiError && error.status === 412) deleteStale = true;
    },
    onSettled: (_: void, __: unknown, team: Team) =>
      Promise.all([
        client.invalidateQueries({ queryKey: keys.teams() }),
        client.invalidateQueries({ queryKey: keys.team(team.id) }),
        client.invalidateQueries({ queryKey: keys.personAll() }),
      ]),
  }));

  // Add people: one person at a time from the ones not yet in the team; the box stays open for the next.
  let adding = $state(false);
  let chosen = $state("");
  let addError = $state("");
  let addSelect: HTMLSelectElement | undefined = $state();
  type Added = { team: Team; principal: string; name: string };
  const add = createMutation(() => ({
    mutationFn: async ({ team, principal }: Added) =>
      body(
        await api.POST("/api/v1/org/teams/{team}/members", {
          params: { path: { team: team.id } },
          body: { principal },
        }),
      ),
    onMutate: () => {
      done = "";
    },
    onSuccess: (_: Member, { team, name }: Added) => {
      chosen = "";
      done = m.added({ name, team: team.name });
    },
    onSettled: (_: Member | undefined, __: unknown, { team }: Added) => refreshAfterMembers(team.id),
  }));
  const addFailure = $derived.by(() => {
    if (!add.isError || !add.variables) return undefined;
    const { name, team } = add.variables;
    if (add.error instanceof ApiError && add.error.status === 409)
      return { taken: m.addTaken({ name, team: team.name }) };
    return { error: add.error, title: m.addFailed({ name, reason: reason(add.error) }) };
  });

  async function openAdd() {
    chosen = "";
    addError = "";
    add.reset();
    adding = true;
    await tick();
    addSelect?.focus();
  }

  function submitAdd(e: SubmitEvent) {
    e.preventDefault();
    if (!t) return;
    const person = personById.get(chosen);
    if (!person) {
      addError = m.addRequired();
      addSelect?.focus();
      return;
    }
    addError = "";
    add.mutate({ team: t, principal: person.id, name: person.name });
  }

  // Remove asks once, naming the member.
  let leaving = $state<Member | undefined>();
  let leaveOpen = $state(false);
  let leaveFailed = $state<{ name: string; error: unknown } | undefined>();
  const leave = createMutation(() => ({
    mutationFn: async ({ team, member }: { team: Team; member: Member }) => {
      await api.DELETE("/api/v1/org/teams/{team}/members/{principal}", {
        params: { path: { team: team.id, principal: member.id } },
      });
    },
    onMutate: () => {
      done = "";
      leaveFailed = undefined;
    },
    onSuccess: (_: void, { team, member }: { team: Team; member: Member }) => {
      leaveOpen = false;
      done = m.removed({ name: member.name, team: team.name });
    },
    onError: (error: unknown, { member }: { team: Team; member: Member }) => {
      leaveOpen = false;
      leaveFailed = { name: member.name, error };
    },
    onSettled: (_: void, __: unknown, { team }: { team: Team; member: Member }) => refreshAfterMembers(team.id),
  }));

  function askRemove(mb: Member) {
    leaving = mb;
    leaveOpen = true;
  }
</script>

<svelte:head>
  <title>{t?.name ?? m.title()} · {frame.areaOrganization()} · {frame.productName()}</title>
</svelte:head>
<div class="k-page">
  <nav class="k-crumbs" aria-label={m.crumbs()}>
    <a href={resolve("/(app)/org/teams")}>{m.title()}</a><span>{t?.name ?? ""}</span>
  </nav>
  {#if missing}
    <div class="k-page-head"><h1>{m.notFoundTitle()}</h1></div>
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="users">
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/org/teams")}>{m.backToList()}</a>{/snippet}
    </Empty>
  {:else if one.isError}
    <div class="k-page-head"><h1>{m.title()}</h1></div>
    <ErrorState error={one.error} onRetry={() => one.refetch()} />
  {:else if !t}
    <Loading lines={5} />
  {:else}
    <div class="obj-head">
      <span class="ic" aria-hidden="true"><Icon name="users" /></span>
      <div>
        <h1>{t.name}</h1>
        <div class="meta" role="group" aria-label={m.teamMeta()}>
          <span>{m.memberCount({ count: t.member_count })}</span>
          <span>{m.workspaceCount({ count: t.workspaces.length })}</span>
          <span>{m.madeOn({ date: date.format(Date.parse(t.created_at)) })}</span>
        </div>
      </div>
      <div class="actions">
        {#if !renaming}<button class="k-btn" onclick={openRename}>{m.rename()}</button>{/if}
        <button class="k-btn" disabled={remove.isPending} onclick={() => (deleteOpen = true)}>
          {m.deleteTeam()}
        </button>
      </div>
    </div>

    {#if done}
      <div class="k-callout k-callout--plain" role="status"><Icon name="check" />{done}</div>
    {/if}
    {#if deleteStale}
      <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{m.deleteStale({ name: t.name })}</div>
    {:else if remove.isError}
      <ErrorState error={remove.error} title={m.deleteFailed({ name: t.name, reason: reason(remove.error) })} />
    {/if}
    {#if leaveFailed}
      <ErrorState
        error={leaveFailed.error}
        title={m.removeFailed({ name: leaveFailed.name, reason: reason(leaveFailed.error) })}
      />
    {/if}

    {#if renaming}
      <form class="k-card p-form stack" onsubmit={submitRename} aria-labelledby="{id}-r" novalidate>
        <h2 id="{id}-r">{m.rename()}</h2>
        {#if stale}
          <div class="k-callout k-callout--warn" role="alert">
            <Icon name="warn" />{m.renameStale({ name: t.name })}
          </div>
        {:else if renameRefused}
          <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{renameRefused}</div>
        {:else if rename.isError}
          <ErrorState error={rename.error} title={m.renameFailed({ reason: reason(rename.error) })} />
        {/if}
        <div class="k-field" class:k-field--error={nameError}>
          <label for="{id}-name">{m.renameLabel()}</label>
          <input
            id="{id}-name"
            class="k-input"
            bind:this={nameInput}
            bind:value={newName}
            autocomplete="off"
            spellcheck="false"
            aria-invalid={nameError ? "true" : undefined}
            aria-describedby={nameError ? `${id}-name-e ${id}-name-h` : `${id}-name-h`}
          />
          <p class="help" id="{id}-name-h">{m.nameHelp()}</p>
          {#if nameError}<p class="k-field-msg" id="{id}-name-e">{nameError}</p>{/if}
        </div>
        <div class="p-form-actions">
          <button class="k-btn k-btn--primary" disabled={rename.isPending}>
            {rename.isPending ? m.saving() : m.save()}
          </button>
          <button type="button" class="k-btn" disabled={rename.isPending} onclick={() => (renaming = false)}>
            {m.cancel()}
          </button>
        </div>
      </form>
    {/if}

    <section class="k-panel p-section" aria-labelledby="{id}-m">
      <div class="k-panel-head">
        <h2 id="{id}-m">{m.members()}</h2>
        {#if !adding}
          <button class="k-btn k-btn--sm" onclick={openAdd}><Icon name="plus" />{m.addPeople()}</button>
        {/if}
      </div>
      {#if adding}
        <form class="k-panel-body p-form stack" onsubmit={submitAdd} aria-labelledby="{id}-a" novalidate>
          <h3 id="{id}-a" class="sr-only">{m.addPeople()}</h3>
          {#if addFailure?.taken}
            <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{addFailure.taken}</div>
          {:else if addFailure}
            <ErrorState error={addFailure.error} title={addFailure.title} />
          {/if}
          {#if people.isPending}
            <Loading lines={1} />
          {:else if people.isError}
            <ErrorState error={people.error} onRetry={() => people.refetch()} />
          {:else if candidates.length === 0}
            <p class="muted">{m.addNobody()}</p>
          {:else}
            <div class="k-field" class:k-field--error={addError}>
              <label for="{id}-who">{m.addLabel()}</label>
              <select
                id="{id}-who"
                class="k-select"
                bind:this={addSelect}
                bind:value={chosen}
                aria-invalid={addError ? "true" : undefined}
                aria-describedby={addError ? `${id}-who-e ${id}-who-h` : `${id}-who-h`}
              >
                <option value="">{m.addChoose()}</option>
                {#each candidates as p (p.id)}<option value={p.id}>{p.name} ({p.email})</option>{/each}
              </select>
              <p class="help" id="{id}-who-h">{m.addHelp()}</p>
              {#if addError}<p class="k-field-msg" id="{id}-who-e">{addError}</p>{/if}
            </div>
          {/if}
          <div class="p-form-actions">
            {#if candidates.length > 0}
              <button class="k-btn k-btn--primary" disabled={add.isPending}>
                {add.isPending ? m.adding() : m.add()}
              </button>
            {/if}
            <button type="button" class="k-btn" disabled={add.isPending} onclick={() => (adding = false)}>
              {m.cancel()}
            </button>
          </div>
        </form>
      {/if}
      {#if members.isPending}
        <div class="k-panel-body"><Loading lines={3} /></div>
      {:else if members.isError}
        <div class="k-panel-body"><ErrorState error={members.error} onRetry={() => members.refetch()} /></div>
      {:else if members.data.length === 0}
        <div class="k-panel-body"><p class="muted">{m.noMembers()}</p></div>
      {:else}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div
          class="k-grid-wrap k-grid-wrap--bare"
          tabindex="0"
          role="region"
          aria-label={m.membersLabel({ name: t.name })}
        >
          <table class="k-grid k-grid--cards">
            <thead>
              <tr>
                <th>{m.colName()}</th>
                <th>{m.colKind()}</th>
                <th>{m.colState()}</th>
                <th>{m.colAdded()}</th>
                <th><span class="sr-only">{m.colActions()}</span></th>
              </tr>
            </thead>
            <tbody>
              {#each members.data as mb (mb.id)}
                {@const person = mb.principal.kind === "person" ? personById.get(mb.id) : undefined}
                <tr>
                  <td class="lead" data-label={m.colName()}>
                    <span class="p-who">
                      {#if mb.principal.kind === "person"}
                        <a href={resolve("/(app)/org/people/[person]", { person: mb.id })}>{mb.name}</a>
                      {:else if mb.principal.kind === "service_principal"}
                        <a
                          href={resolve("/(app)/org/service-principals/[service_principal]", {
                            service_principal: mb.id,
                          })}
                        >
                          {mb.name}
                        </a>
                      {:else}
                        <span>{mb.name}</span>
                      {/if}
                      {#if mb.email}<span class="p-email">{mb.email}</span>{/if}
                    </span>
                  </td>
                  <td data-label={m.colKind()}>{kindWord(mb.principal.kind)}</td>
                  <td data-label={m.colState()}>
                    {#if person}
                      {@const tone = stateTone(person.state)}
                      <span class="k-badge {tone === 'plain' ? 'k-badge--nodot' : `k-badge--${tone}`}">
                        {stateWord(person.state)}
                      </span>
                    {/if}
                  </td>
                  <td data-label={m.colAdded()}>{date.format(Date.parse(mb.added_at))}</td>
                  <td data-label={m.colActions()}>
                    <span class="p-actions">
                      <button
                        class="k-btn k-btn--sm"
                        aria-label={m.removeName({ name: mb.name, team: t.name })}
                        disabled={leave.isPending}
                        onclick={() => askRemove(mb)}
                      >
                        {m.remove()}
                      </button>
                    </span>
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>

    <section class="k-panel p-section" aria-labelledby="{id}-w">
      <div class="k-panel-head"><h2 id="{id}-w">{m.workspaces()}</h2></div>
      <div class="k-panel-body stack">
        {#if t.workspaces.length === 0}
          <p class="muted">{m.noWorkspaces()}</p>
        {:else}
          <ul class="p-roles" aria-label={m.workspaces()}>
            {#each workspaceRoles(t) as w (w)}<li>{w}</li>{/each}
          </ul>
          <p class="muted">{m.workspacesNote()}</p>
        {/if}
      </div>
    </section>

    <Confirm
      bind:open={deleteOpen}
      title={m.deleteTitle({ name: t.name })}
      action={m.deleteTeam()}
      danger
      busy={remove.isPending}
      onconfirm={() => remove.mutate(t)}
    >
      <p>{t.member_count === 0 ? m.deleteBodyEmpty() : m.deleteBody({ count: t.member_count })}</p>
    </Confirm>
    {#if leaving}
      {@const mb = leaving}
      <Confirm
        bind:open={leaveOpen}
        title={m.removeTitle({ name: mb.name, team: t.name })}
        action={m.remove()}
        danger
        busy={leave.isPending}
        onconfirm={() => leave.mutate({ team: t, member: mb })}
      >
        <p>{m.removeBody({ name: mb.name, team: t.name })}</p>
      </Confirm>
    {/if}
  {/if}
</div>
