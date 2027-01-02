<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One team, `/org/teams/{team}`: its role, who is in it and what it can use. Add people is the main button; Rename (a
     merge patch with `If-Match`: a `412` says someone else changed the team, a `409` that another team has the name),
     Give access and Delete are in the menu. A team owns nothing, so Delete asks for no new owner. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/teams.ts";
  import * as w from "#lib/i18n/gen/teampage.ts";
  import * as tabs from "#lib/i18n/gen/peopletabs.ts";
  import { inBoth, placesOf, placesQuery } from "#lib/people/places.ts";
  import { seenText } from "#lib/people/seen.ts";
  import SeenLine from "#lib/people/SeenLine.svelte";
  import { PEOPLE_TEAM_EVENTS, peopleQuery, personQuery, roleWord } from "#lib/people/state.ts";
  import { keys } from "#lib/query.ts";
  import { meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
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
  } from "#lib/teams/model.ts";
  import { teamsQuery } from "#lib/teams/query.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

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
  const back = { href: resolve("/(app)/org/teams"), label: tabs.teams() };
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));
  const personById = $derived(new Map((people.data ?? []).map((p) => [p.id, p])));
  const candidates = $derived(addable(people.data ?? [], members.data ?? []));

  const every = createQuery(() => placesQuery());
  const places = $derived(every.data ?? []);
  const me = createQuery(meQuery);
  const mine = createQuery(() => ({ ...personQuery(me.data?.id ?? ""), enabled: me.data !== undefined }));
  const teams = createQuery(() => teamsQuery());
  // Data is given where the team and the caller both are: only a member finds it, and only a member can use it.
  const givePlaces = $derived(
    t && mine.data && teams.data ? inBoth(t.workspaces, placesOf(mine.data, teams.data)) : [],
  );
  // A minute's tick, so that "today" is "yesterday" past midnight while the page is open.
  let now = $state(Date.now());
  $effect(() => {
    const tick = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(tick);
  });

  // The role in each workspace; where the caller could give the team a first one, that too.
  type Place = { id: string; name: string; role: string };
  const roles = $derived.by((): Place[] => {
    if (!t) return [];
    const held = t.workspaces.map((x) => ({ id: x.id, name: x.name, role: x.role === "member" ? "" : x.role }));
    const none = places.filter((x) => !held.some((h) => h.id === x.id)).map((x) => ({ ...x, role: "" }));
    return [...held, ...none].sort((a, b) => a.name.localeCompare(b.name));
  });
  const held = $derived(roles.filter((r) => r.role !== ""));
  /** Whether a place is named: there are several, or the team has a role in one the list does not show. */
  const several = $derived(severalWorkspaces() === true || roles.length > 1);
  function roleLine(role: string): string {
    const words: Record<string, () => string> = { viewer: w.viewer, operator: w.operator, admin: w.admin };
    return role === "" ? w.none() : (words[role]?.() ?? roleWord(role));
  }

  // The windows are read with their first opening.
  const forms = () => import("#lib/ui/forms.ts");
  const roleWindow = () => import("#lib/people/RoleWindow.svelte");
  const giveWindow = () => import("#lib/people/GiveWindow.svelte");
  let shown = $state.raw<{ is: "role"; at: Place } | { is: "give" }>();
  function show(next: typeof shown) {
    done = "";
    shown = next;
  }
  /** Brings what a row at the bottom of the page did into sight: it is said at the top. */
  const seenNow = (el: HTMLElement) => el.scrollIntoView({ block: "center" });

  let done = $state("");
  // A change of the members touches the team (its count), the member list and a person's row (their teams), and
  // what a service account can use through it. The team is the mutation's own, not the page's: the page may show
  // another team by the time it settles.
  const refreshAfterMembers = (team: string) =>
    Promise.all([
      client.invalidateQueries({ queryKey: keys.teamAll() }),
      client.invalidateQueries({ queryKey: keys.teamMembers(team) }),
      client.invalidateQueries({ queryKey: keys.personAll() }),
      client.invalidateQueries({ queryKey: keys.servicePrincipalAll() }),
    ]);

  // Rename: the name only, based on the version read when the form opened (`base`). A 412 reads the team again,
  // says so and bases the typed name, which stays, on that read.
  let renaming = $state(false);
  let base = $state<Team | undefined>();
  let newName = $state("");
  let nameError = $state("");
  let stale = $state(false);
  // Each opening of the form has its own number; a save carries the one it was sent from.
  let opened = $state(0);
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

  // Another team's page (same route, no remount): no window, notice or rename draft carries over to it.
  let shownFor: string | undefined;
  $effect(() => {
    const current = teamId;
    if (shownFor !== undefined && current !== shownFor) {
      adding = false;
      shown = undefined;
      leaveOpen = false;
      leaveFailed = undefined;
      deleteOpen = false;
      done = "";
    }
    shownFor = current;
  });
  $effect(() => {
    if (base !== undefined && base.id !== teamId) {
      renaming = false;
      newName = "";
      base = undefined;
    }
  });
  const renameRefused = $derived(rename.isError ? nameRefusal(rename.error, rename.variables?.name ?? "") : undefined);

  function openRename() {
    if (!t) return;
    base = t;
    newName = t.name;
    nameError = "";
    stale = false;
    rename.reset();
    opened += 1;
    renaming = true;
  }

  function submitRename() {
    const from = base;
    if (!from) return;
    const problem = nameProblem(newName);
    nameError = problem ?? "";
    if (problem) return;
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
        client.invalidateQueries({ queryKey: keys.servicePrincipalAll() }),
      ]),
  }));

  // Add people: one person at a time from the ones not yet in the team; the dialog closes when they are in.
  let adding = $state(false);
  let addUsed = $state(false);
  let chosen = $state("");
  let addError = $state("");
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
      // Another team's page by now: that page's own dialog and message stay as they are.
      if (teamId !== team.id) return;
      adding = false;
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

  function openAdd() {
    chosen = "";
    addError = "";
    add.reset();
    addUsed = true;
    adding = true;
  }

  function submitAdd() {
    if (!t) return;
    if (people.isSuccess && candidates.length === 0) {
      adding = false;
      return;
    }
    const person = personById.get(chosen);
    if (!person) {
      addError = m.addRequired();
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
      if (teamId !== team.id) return;
      leaveOpen = false;
      done = m.removed({ name: member.name, team: team.name });
    },
    onError: (error: unknown, { team, member }: { team: Team; member: Member }) => {
      if (teamId !== team.id) return;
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
  <title>{t?.name ?? tabs.teams()} · {frame.areaOrganization()} · {frame.productName()}</title>
</svelte:head>
<div class="k-page">
  {#if missing}
    <PageHead title={m.notFoundTitle()} {back} />
    <Empty heading={2} title={m.notFoundTitle()} body={m.notFoundBody()} icon="users">
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/org/teams")}>{m.backToList()}</a>{/snippet}
    </Empty>
  {:else if one.isError}
    <PageHead title={tabs.teams()} {back} />
    <ErrorState error={one.error} onRetry={() => one.refetch()} />
  {:else if !t}
    <PageHead title={tabs.teams()} {back} />
    <Loading lines={5} />
  {:else}
    <PageHead title={t.name} {back} bar>
      {#snippet actions()}
        <button class="k-btn k-btn--primary" onclick={openAdd}><Icon name="plus" />{m.addPeople()}</button>
        <MoreMenu name={t.name}>
          {#snippet items(close)}
            {@const item = (run: () => void) => () => {
              close();
              run();
            }}
            {#if givePlaces.length > 0}
              <button type="button" role="menuitem" onclick={item(() => show({ is: "give" }))}>{w.giveAccess()}</button>
            {/if}
            <button type="button" role="menuitem" onclick={item(openRename)}>{m.rename()}</button>
            <button
              type="button"
              role="menuitem"
              class="danger"
              disabled={remove.isPending}
              onclick={item(() => (deleteOpen = true))}
            >
              {m.deleteTeam()}
            </button>
          {/snippet}
        </MoreMenu>
      {/snippet}
    </PageHead>

    {#if done}
      <div class="k-callout k-callout--plain" role="status" {@attach seenNow}><Icon name="check" />{done}</div>
    {/if}
    {#if deleteStale}
      <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{m.deleteStale({ name: t.name })}</div>
    {:else if remove.isError}
      <ErrorState error={remove.error} title={m.deleteFailed({ name: t.name, reason: reason(remove.error) })} />
    {/if}
    {#if leaveFailed}
      <div {@attach seenNow}>
        <ErrorState
          error={leaveFailed.error}
          title={m.removeFailed({ name: leaveFailed.name, reason: reason(leaveFailed.error) })}
        />
      </div>
    {/if}

    <ul class="k-list k-list--facts" aria-label={w.about()}>
      {#each roles as r (r.id)}
        {#snippet change()}
          <button
            type="button"
            class="k-btn k-btn--ghost"
            aria-label={several ? w.changeRoleIn({ workspace: r.name }) : w.changeRole()}
            onclick={() => show({ is: "role", at: r })}
          >
            {w.change()}
          </button>
        {/snippet}
        <ListRow
          icon="user"
          name={several ? w.roleIn({ workspace: r.name }) : w.role()}
          line={roleLine(r.role)}
          end={places.some((x) => x.id === r.id) ? change : undefined}
        />
      {:else}
        <ListRow icon="user" name={w.role()} line={w.none()} />
      {/each}
    </ul>

    <section class="k-part" aria-labelledby="{id}-m">
      <h2 id="{id}-m">{m.members()}</h2>
      {#if members.isPending}
        <Loading lines={3} />
      {:else if members.isLoadingError}
        <ErrorState read error={members.error} onRetry={() => members.refetch()} />
      {:else if !members.data?.length}
        <p class="muted">{m.noMembers()}</p>
      {:else}
        <ul class="k-list k-list--facts" aria-label={m.membersLabel({ name: t.name })}>
          {#each members.data as mb (mb.id)}
            {@const kind = mb.principal.kind}
            {@const person = kind === "person" ? personById.get(mb.id) : undefined}
            {#snippet line()}
              {#if person}<SeenLine email={person.email} seen={seenText(person, now)} />{:else}{mb.email ??
                  kindWord(kind)}{/if}
            {/snippet}
            {#snippet takeOut()}
              <button
                type="button"
                class="k-btn k-btn--ghost"
                aria-label={m.removeName({ name: mb.name, team: t.name })}
                disabled={leave.isPending}
                onclick={() => askRemove(mb)}
              >
                {m.remove()}
              </button>
            {/snippet}
            <ListRow
              person={kind === "person"}
              icon={kind === "person" ? undefined : kind === "agent" ? "cpu" : "key"}
              name={mb.name}
              href={kind === "person"
                ? resolve("/(app)/org/people/[person]", { person: mb.id })
                : kind === "service_principal"
                  ? resolve("/(app)/org/service-principals/[service_principal]", { service_principal: mb.id })
                  : undefined}
              {line}
              end={takeOut}
            />
          {/each}
        </ul>
      {/if}
    </section>

    {#if held.length > 0}
      <section class="k-part" aria-labelledby="{id}-use">
        <h2 id="{id}-use">{w.canUse()}</h2>
        <ul class="k-list k-list--facts">
          {#each held as r (r.id)}
            <ListRow
              icon="folder"
              name={several ? w.canUseIn({ workspace: r.name }) : w.canUseRow()}
              href={resolve("/(app)/w/[ws]/access/[principal]", { ws: r.name, principal: t.id })}
              line={w.canUseLine()}
            />
          {/each}
        </ul>
      </section>
    {/if}

    {#if shown?.is === "role"}
      {@const at = shown.at}
      <Lazy load={roleWindow}>
        {#snippet children(RoleWindow)}
          <RoleWindow
            who={t}
            place={at}
            named={several}
            own={t.workspaces.find((x) => x.id === at.id)?.role}
            onsaved={(role) =>
              (done = several
                ? w.roleSavedIn({ name: t.name, workspace: at.name, role })
                : w.roleSaved({ name: t.name, role }))}
            onclose={() => (shown = undefined)}
          />
        {/snippet}
      </Lazy>
    {:else if shown?.is === "give"}
      <Lazy load={giveWindow}>
        {#snippet children(GiveWindow)}
          <GiveWindow
            who={{ id: t.id, name: t.name, kind: "team" }}
            places={givePlaces}
            ongiven={(name, data) => (done = w.given({ name, data }))}
            onclose={() => (shown = undefined)}
          />
        {/snippet}
      </Lazy>
    {/if}

    {#if opened > 0}
      <Lazy load={forms}>
        {#snippet children(ui)}
          <ui.FormDialog
            bind:open={renaming}
            title={m.rename()}
            action={m.save()}
            busy={rename.isPending}
            onsubmit={submitRename}
          >
            {#snippet notice()}
              {#if stale}
                <div class="k-callout k-callout--warn" role="alert">
                  <Icon name="warn" />{m.renameStale({ name: t.name })}
                </div>
              {:else if renameRefused}
                <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{renameRefused}</div>
              {:else if rename.isError}
                <ErrorState error={rename.error} title={m.renameFailed({ reason: reason(rename.error) })} />
              {/if}
            {/snippet}
            <ui.Field label={m.renameLabel()} error={nameError}>
              {#snippet control(at)}
                <input class="k-input" {...at} bind:value={newName} autocomplete="off" spellcheck="false" />
              {/snippet}
            </ui.Field>
          </ui.FormDialog>
        {/snippet}
      </Lazy>
    {/if}
    {#if addUsed}
      <Lazy load={forms}>
        {#snippet children(ui)}
          <ui.FormDialog
            bind:open={adding}
            title={m.addPeople()}
            action={m.add()}
            busy={add.isPending}
            onsubmit={submitAdd}
          >
            {#snippet notice()}
              {#if addFailure?.taken}
                <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{addFailure.taken}</div>
              {:else if addFailure}
                <ErrorState error={addFailure.error} title={addFailure.title} />
              {/if}
            {/snippet}
            {#if people.isPending}
              <Loading lines={1} />
            {:else if people.isError}
              <ErrorState error={people.error} onRetry={() => people.refetch()} />
            {:else if candidates.length === 0}
              <p class="muted">{m.addNobody()}</p>
            {:else}
              <ui.Field label={m.addLabel()} help={m.addHelp()} error={addError}>
                {#snippet control(at)}
                  <span class="k-select-wrap">
                    <select class="k-select" {...at} bind:value={chosen}>
                      <option value="">{m.addChoose()}</option>
                      {#each candidates as p (p.id)}<option value={p.id}>{p.name} ({p.email})</option>{/each}
                    </select>
                    <Icon name="cd" small />
                  </span>
                {/snippet}
              </ui.Field>
            {/if}
          </ui.FormDialog>
        {/snippet}
      </Lazy>
    {/if}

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
