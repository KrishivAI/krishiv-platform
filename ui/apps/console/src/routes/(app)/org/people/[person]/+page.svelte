<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One person of the organization, `/org/people/{person}`: their role and teams, what they can use and own, and their
     sign-in. Every change starts at its row; Give access is the main button. Rename (a merge patch with `If-Match`; a
     `412` says someone else changed the person) is in the menu. A new invitation and the resets show their link once.
     Suspend asks who takes over what they own, or nobody. The API has no Remove. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { SECRET } from "#lib/api/secret.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/people.ts";
  import * as t from "#lib/i18n/gen/personpage.ts";
  import * as seen from "#lib/i18n/gen/personseen.ts";
  import * as tabs from "#lib/i18n/gen/peopletabs.ts";
  import {
    type Held,
    heldRoles,
    kindWord,
    nameProblem,
    newOwners,
    notTheirs,
    type OneUseCode,
    ownedQuery,
    peopleQuery,
    type Person,
    personQuery,
    refusal,
    roleWord,
  } from "#lib/people/model.ts";
  import { inBoth, placesOf, placesQuery } from "#lib/people/places.ts";
  import { seenText } from "#lib/people/seen.ts";
  import { PEOPLE_TEAM_EVENTS } from "#lib/people/state.ts";
  import { keys } from "#lib/query.ts";
  import { meQuery, workspacesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { teamsQuery } from "#lib/teams/query.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const personId = $derived(page.params.person ?? "");
  const back = $derived({ href: resolve("/(app)/org/people"), label: tabs.people() });
  const one = createQuery(() => personQuery(personId));
  $effect(() => getLive()?.watch(PEOPLE_TEAM_EVENTS));
  const owned = createQuery(() => ownedQuery(personId));
  const me = createQuery(meQuery);
  const workspaces = createQuery(workspacesQuery);
  const teams = createQuery(() => teamsQuery());
  const every = createQuery(() => placesQuery());
  const places = $derived(every.data ?? []);
  const mine = createQuery(() => ({ ...personQuery(me.data?.id ?? ""), enabled: me.data !== undefined }));
  const client = useQueryClient();
  const id = $props.id();

  const p = $derived(one.data);
  // Data is given where both are: only a member finds it, and only a member can use it.
  const givePlaces = $derived(
    p && mine.data && teams.data ? inBoth(placesOf(p, teams.data), placesOf(mine.data, teams.data)) : [],
  );
  const self = $derived(p !== undefined && p.id === me.data?.id);
  const missing = $derived(one.error instanceof ApiError && one.error.status === 404);
  // A minute's tick, so that "today" is "yesterday" past midnight while the page is open.
  let now = $state(Date.now());
  $effect(() => {
    const tick = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(tick);
  });

  // The role in each workspace; where the caller could give the person a first one, that too.
  const roles = $derived.by((): Held[] => {
    if (!p) return [];
    const held = heldRoles(p, teams.data);
    const none = places.filter((w) => !held.some((h) => h.id === w.id));
    return [...held, ...none.map((w) => ({ ...w, role: "", teams: [], own: true }))];
  });
  /** Whether a place is named: there are several, or a team gives a role in one the list does not show. */
  const several = $derived(severalWorkspaces() === true || roles.length > 1);
  function roleLine({ role, teams, own }: Held): string {
    const words: Record<string, () => string> = { viewer: t.viewer, operator: t.operator, admin: t.admin };
    if (role === "" || role === "member") return t.member();
    if (own) return words[role]?.() ?? roleWord(role);
    return t.through({ role: roleWord(role), teams: teams.join(", ") });
  }
  const names = (list: readonly { name: string }[]) =>
    list
      .map((x) => x.name)
      .sort((a, b) => a.localeCompare(b))
      .join(", ");

  // The windows that change something are read with their first opening.
  type Open = { is: "role"; at: Held } | { is: "teams" } | { is: "give" };
  let shown = $state.raw<Open>();
  const roleWindow = () => import("#lib/people/RoleWindow.svelte");
  const teamsWindow = () => import("#lib/people/TeamsWindow.svelte");
  const giveWindow = () => import("#lib/people/GiveWindow.svelte");
  const question = () => import("#lib/computes/Confirm.svelte");
  const resetWindow = () => import("#lib/people/ResetWindow.svelte");
  const linkWindow = () => import("#lib/people/LinkWindow.svelte");
  function show(next: Open) {
    done = "";
    failed = undefined;
    shown = next;
  }
  const mayGive = $derived(!self && p !== undefined && p.state !== "deactivated" && givePlaces.length > 0);
  /** Brings what a row at the bottom of the page did into sight: it is said at the top. */
  const seenNow = (el: HTMLElement) => el.scrollIntoView({ block: "center" });

  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));
  // An owned object's workspace by id, for its name and the link to it; one the first page of workspaces does not hold
  // has neither.
  const wsName = (wsId: string) => workspaces.data?.items.find((w) => w.id === wsId)?.name;

  // Rename: the name only, based on the version read when the form opened (`base`). Someone else's change in
  // between is a 412: the page reads the person again, says so and bases the typed name, which stays in the box, on
  // that read.
  const forms = () => import("#lib/ui/forms.ts");
  let renaming = $state(false);
  let base = $state<Person | undefined>();
  let newName = $state("");
  let nameError = $state("");
  let stale = $state(false);
  // Each opening of the form has its own number; a save carries the one it was sent from.
  let opened = $state(0);
  type Rename = { person: Person; name: string; form: number };
  const rename = createMutation(() => ({
    mutationFn: async ({ person, name }: Rename) =>
      body(
        await api.PATCH("/api/v1/org/people/{person}", {
          params: { path: { person: person.id }, header: ifMatch(person.version) },
          body: { name },
        }),
      ),
    onMutate: () => {
      stale = false;
      done = "";
    },
    onSuccess: (updated: Person, { form }: Rename) => {
      client.setQueryData(keys.person(updated.id), updated);
      // A form opened again on this holder while the save was in flight saves on top of it, not of the read before.
      if (base?.id === updated.id) base = updated;
      // Another holder's page now (same route, no remount), or this form was closed and opened again while the
      // save was in flight: the answer closes only the form that sent it, and speaks only on its subject's page.
      if (personId !== updated.id) return;
      if (form === opened) renaming = false;
      done = m.renamed({ name: updated.name });
    },
    onError: async (error: unknown, { person }: Rename) => {
      if (!(error instanceof ApiError && error.status === 412) || personId !== person.id) return;
      stale = true;
      try {
        const fresh = await client.fetchQuery({ ...personQuery(person.id), staleTime: 0 });
        if (base?.id === fresh.id) base = fresh;
      } catch {
        // Not read again: the next save sends the old version and is refused the same way.
      }
    },
    onSettled: () => client.invalidateQueries({ queryKey: keys.personAll() }),
  }));

  // Another person's page (same route, no remount): a rename draft never carries over to them.
  $effect(() => {
    if (base !== undefined && base.id !== personId) {
      renaming = false;
      base = undefined;
    }
  });

  function openRename() {
    if (!p) return;
    base = p;
    newName = p.name;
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
    rename.mutate({ person: from, name: newName.trim(), form: opened });
  }

  // The actions. Suspend, Reset second step (`reset2`), Reset sign-in and Sign out everywhere ask first; Restore and
  // Resend do not.
  type Action = "suspend" | "restore" | "resend" | "reset2" | "reset" | "signout";
  type Act = { person: Person; to: Action; reassign?: string; emailTo?: string | undefined };
  let asking = $state<Action | undefined>();
  let askOpen = $state(false);
  // Suspend's new owner: "" keeps the person as owner (the request sends no `reassign_to`).
  let reassignTo = $state("");
  // The address typed for a reset's email is not theirs: the window stays, and nothing was reset.
  let wrongAddress = $state(false);
  let done = $state("");
  // A failure carries the person it is about: it can come after the page went to another one. `target` is the new owner
  // a refused Suspend named.
  let failed = $state.raw<{ error: unknown; name: string; target: string | undefined } | undefined>();
  // The link carries the person it was made for: it can answer after the page went to another one, and it cannot be
  // read again.
  let code = $state<{ for: Action; code: OneUseCode; person: Person } | undefined>();
  // Another person's page: a link, a notice or a failure shown for the last person never carries over.
  let shownFor: string | undefined;
  $effect(() => {
    const current = personId;
    if (shownFor !== undefined && current !== shownFor) {
      done = "";
      failed = undefined;
      code = undefined;
      shown = undefined;
      askOpen = false;
    }
    shownFor = current;
  });
  const others = createQuery(() => ({ ...peopleQuery(), enabled: asking === "suspend" }));
  const owners = $derived(p ? newOwners(others.data ?? [], p.id) : []);

  // A resend or reset answers a one-use link: shown once in `code`, kept in no mutation (#lib/api/secret.ts).
  const act = createMutation(() => ({
    ...SECRET,
    mutationFn: async ({ person, to, reassign, emailTo }: Act) => {
      const path = { params: { path: { person: person.id } } };
      const reset = { ...path, ...(emailTo !== undefined && { body: { email_to: emailTo } }) };
      if (to === "suspend")
        body(
          await api.POST("/api/v1/org/people/{person}:deactivate", {
            ...path,
            body: reassign ? { reassign_to: reassign } : {},
          }),
        );
      else if (to === "restore") body(await api.POST("/api/v1/org/people/{person}:reactivate", path));
      else if (to === "resend") return body(await api.POST("/api/v1/org/people/{person}:reinvite", path));
      else if (to === "reset2") return body(await api.POST("/api/v1/org/people/{person}:reset-second-step", reset));
      else if (to === "reset") return body(await api.POST("/api/v1/org/people/{person}:reset-credentials", reset));
      else await api.POST("/api/v1/org/people/{person}/sessions:revoke-all", path);
      return undefined;
    },
    onMutate: () => {
      failed = undefined;
      done = "";
      code = undefined;
      wrongAddress = false;
    },
    onSuccess: (answer: OneUseCode | undefined, { person, to }: Act) => {
      act.reset();
      // Only a resend and the two resets answer a link: it cannot be read again, so it is shown wherever the page went.
      if (answer) code = { for: to, code: answer, person };
      // On another person's page by now, what is asked there stays open.
      if (personId === person.id) askOpen = false;
      if (to === "suspend") done = m.suspended({ name: person.name });
      else if (to === "restore") done = m.restored({ name: person.name });
      else if (to === "signout") done = m.signedOutAll({ name: person.name });
    },
    onError: (error: unknown, { person, reassign, emailTo }: Act) => {
      act.reset(); // the address typed is in its variables
      const here = personId === person.id;
      if (here && emailTo !== undefined && notTheirs(error)) {
        wrongAddress = true;
        return;
      }
      if (here) askOpen = false;
      const target = reassign === undefined ? undefined : others.data?.find((o) => o.id === reassign)?.name;
      failed = { error, name: person.name, target };
    },
    onSettled: () => client.invalidateQueries({ queryKey: keys.personAll() }),
  }));

  function ask(to: Action) {
    asking = to;
    wrongAddress = false;
    reassignTo = "";
    askOpen = true;
  }
</script>

<svelte:head>
  <title>{p?.name ?? tabs.people()} · {frame.areaOrganization()} · {frame.productName()}</title>
</svelte:head>
<div class="k-page">
  {#if missing}
    <PageHead title={m.notFoundTitle()} {back} />
    <Empty heading={2} title={m.notFoundTitle()} body={m.notFoundBody()} icon="users">
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/org/people")}>{m.backToList()}</a>{/snippet}
    </Empty>
  {:else if one.isError || !p}
    <PageHead title={tabs.people()} {back} />
    {#if one.isError}
      <ErrorState error={one.error} onRetry={() => one.refetch()} />
    {:else}
      <Loading lines={5} />
    {/if}
  {:else}
    {#snippet actions()}
      {#if mayGive}
        <button class="k-btn k-btn--primary" onclick={() => show({ is: "give" })}>{t.giveAccess()}</button>
      {/if}
      <MoreMenu name={p.name}>
        {#snippet items(close)}
          <button
            type="button"
            role="menuitem"
            onclick={() => {
              close();
              openRename();
            }}
          >
            {m.rename()}
          </button>
        {/snippet}
      </MoreMenu>
    {/snippet}
    <PageHead
      title={self ? seen.you({ name: p.name }) : p.name}
      {back}
      lead={seen.lead({ email: p.email, seen: seenText(p, now) })}
      bar={mayGive}
      {actions}
    />

    {#if done}
      <div class="k-callout k-callout--plain" role="status" {@attach seenNow}><Icon name="check" />{done}</div>
    {/if}
    {#if failed}
      {@const refused = refusal(failed.error, failed.name, { target: failed.target, wsName, named: several })}
      <div {@attach seenNow}>
        {#if refused}
          <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{refused}</div>
        {:else}
          <ErrorState
            error={failed.error}
            title={m.actionFailedPerson({ name: failed.name, reason: reason(failed.error) })}
          />
        {/if}
      </div>
    {/if}

    {#snippet does(label: string, run: () => void, full = label)}
      <button type="button" class="k-btn k-btn--ghost" aria-label={full} disabled={act.isPending} onclick={run}>
        {label}
      </button>
    {/snippet}

    <ul class="k-list k-list--facts" aria-label={m.personMeta()}>
      {#each roles as r (r.id)}
        {#snippet change()}
          {@render does(
            t.change(),
            () => show({ is: "role", at: r }),
            several ? t.changeRoleIn({ workspace: r.name }) : t.changeRole(),
          )}
        {/snippet}
        <ListRow
          icon="user"
          name={several ? t.roleIn({ workspace: r.name }) : t.role()}
          line={roleLine(r)}
          end={places.some((w) => w.id === r.id) ? change : undefined}
        />
      {:else}
        <ListRow icon="user" name={t.role()} line={t.member()} />
      {/each}
      {#snippet changeTeams()}{@render does(t.change(), () => show({ is: "teams" }), t.changeTeams())}{/snippet}
      <ListRow icon="users" name={t.teams()} line={names(p.teams) || t.noTeams()} end={changeTeams} />
    </ul>

    {@const held = roles.filter((r) => r.role !== "")}
    {#if held.length > 0}
      <section class="k-part" aria-labelledby="{id}-use">
        <h2 id="{id}-use">{t.canUse()}</h2>
        <ul class="k-list k-list--facts">
          {#each held as w (w.id)}
            <ListRow
              icon="folder"
              name={several ? t.canUseIn({ workspace: w.name }) : t.canUseRow()}
              href={resolve("/(app)/w/[ws]/access/[principal]", { ws: w.name, principal: p.id })}
              line={t.canUseLine()}
            />
          {/each}
        </ul>
      </section>
    {/if}

    {#if owned.isError}
      <section class="k-part" aria-labelledby="{id}-owns">
        <h2 id="{id}-owns">{t.owns()}</h2>
        <ErrorState read error={owned.error} onRetry={() => owned.refetch()} />
      </section>
    {:else if owned.data?.length}
      <section class="k-part" aria-labelledby="{id}-owns">
        <h2 id="{id}-owns">{t.owns()}</h2>
        <ul class="k-list k-list--facts">
          {#each owned.data as o (o.id)}
            {@const ws = wsName(o.workspace)}
            <ListRow
              icon={o.kind === "job" ? "jobs" : o.kind === "compute" ? "cpu" : "file"}
              name={o.name}
              href={!ws
                ? undefined
                : o.kind === "compute"
                  ? resolve("/(app)/w/[ws]/computes/[compute]", { ws, compute: o.name })
                  : o.kind === "job"
                    ? resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: o.name })
                    : undefined}
              line={several && ws ? t.ownsIn({ kind: kindWord(o.kind), workspace: ws }) : kindWord(o.kind)}
            />
          {/each}
        </ul>
      </section>
    {/if}

    <section class="k-part" aria-labelledby="{id}-sign">
      <h2 id="{id}-sign">{t.signIn()}</h2>
      <ul class="k-list k-list--facts">
        {#if self}
          <ListRow icon="key" name={t.ownSignIn()} href={resolve("/(app)/me")} line={t.ownSignInLine()} />
        {:else}
          {#if p.state === "deactivated"}
            <!-- Nobody suspended is signed in, or signs in: only the way back is of use. -->
            {#snippet restore()}{@render does(m.restore(), () => act.mutate({ person: p, to: "restore" }))}{/snippet}
            <ListRow icon="x" tone="warn" name={t.suspended()} line={t.suspendedLine({ name: p.name })} end={restore} />
          {:else if p.state === "pending"}
            {#snippet newLink()}{@render does(t.newLink(), () => act.mutate({ person: p, to: "resend" }))}{/snippet}
            <ListRow icon="key" name={t.invitation()} line={t.invitationLine({ name: p.name })} end={newLink} />
          {:else}
            {#snippet signOut()}{@render does(t.signOut(), () => ask("signout"))}{/snippet}
            {#snippet both()}{@render does(t.reset(), () => ask("reset"), m.resetSignIn())}{/snippet}
            {#snippet second()}{@render does(t.reset(), () => ask("reset2"), m.resetSecondStep())}{/snippet}
            <ListRow icon="lock" name={m.signOutAll()} line={t.signOutLine()} end={signOut} />
            <ListRow icon="key" name={t.both()} line={t.bothLine()} end={both} />
            <ListRow icon="key" name={t.second()} line={t.secondLine()} end={second} />
          {/if}
          {#if p.state !== "deactivated"}
            {#snippet suspend()}{@render does(m.suspend(), () => ask("suspend"))}{/snippet}
            <ListRow icon="x" name={m.suspend()} line={t.suspendLine()} end={suspend} />
          {/if}
        {/if}
      </ul>
    </section>

    {#if shown?.is === "role"}
      {@const at = shown.at}
      {@const own = p.workspaces.find((w) => w.id === at.id)?.role}
      {@const through = heldRoles({ workspaces: [], teams: p.teams }, teams.data).find((w) => w.id === at.id)}
      <Lazy load={roleWindow}>
        {#snippet children(RoleWindow)}
          <RoleWindow
            who={p}
            place={at}
            named={several}
            {own}
            through={through && through.role !== "member" ? through : undefined}
            onsaved={(role) =>
              (done = several
                ? t.roleSavedIn({ name: p.name, workspace: at.name, role })
                : t.roleSaved({ name: p.name, role }))}
            onclose={() => (shown = undefined)}
          />
        {/snippet}
      </Lazy>
    {:else if shown?.is === "teams"}
      <Lazy load={teamsWindow}>
        {#snippet children(TeamsWindow)}
          <TeamsWindow
            who={p}
            member={p.teams}
            onsaved={() => (done = t.teamsSaved({ name: p.name }))}
            onclose={() => (shown = undefined)}
          />
        {/snippet}
      </Lazy>
    {:else if shown?.is === "give"}
      <Lazy load={giveWindow}>
        {#snippet children(GiveWindow)}
          <GiveWindow
            who={{ id: p.id, name: p.name, kind: "person" }}
            places={givePlaces}
            ongiven={(name, data) => (done = t.given({ name, data }))}
            onclose={() => (shown = undefined)}
          />
        {/snippet}
      </Lazy>
    {/if}
    {#if opened > 0}
      <!-- Loaded when the form is first opened; it then stays, with what was typed. -->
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
                  <Icon name="warn" />{m.renameStale({ name: p.name })}
                </div>
              {:else if rename.isError}
                <ErrorState error={rename.error} title={m.renameFailed({ reason: reason(rename.error) })} />
              {/if}
            {/snippet}
            <ui.Field label={m.renameLabel()} error={nameError}>
              {#snippet control(at)}<input class="k-input" {...at} bind:value={newName} autocomplete="off" />{/snippet}
            </ui.Field>
          </ui.FormDialog>
        {/snippet}
      </Lazy>
    {/if}

    {#if asking === "suspend"}
      {@const count = owned.data?.length ?? 0}
      <!-- Suspend waits for what the person owns: an unread list is not an empty one, and owned objects need the
           new-owner choice. -->
      <Lazy load={question}>
        {#snippet children(Confirm)}
          <Confirm
            bind:open={askOpen}
            title={m.suspendTitle({ name: p.name })}
            action={m.suspend()}
            danger
            busy={act.isPending || !owned.isSuccess}
            onconfirm={() => act.mutate({ person: p, to: "suspend", reassign: reassignTo || undefined })}
          >
            {#if owned.isPending}
              <Loading lines={2} />
            {:else if owned.isError}
              <ErrorState error={owned.error} onRetry={() => owned.refetch()} />
            {:else if count === 0}
              <p>{m.suspendBody({ name: p.name })}</p>
            {:else}
              <p>{m.suspendBodyMove({ name: p.name })}</p>
              <div class="k-field">
                <label for="{id}-owner">{m.newOwner()}</label>
                <span class="k-select-wrap">
                  <select id="{id}-owner" class="k-select" bind:value={reassignTo} aria-describedby="{id}-owner-h">
                    <option value="">{m.keepOwner({ name: p.name })}</option>
                    {#each owners as o (o.id)}<option value={o.id}>{o.name} ({o.email})</option>{/each}
                  </select>
                  <Icon name="cd" small />
                </span>
                <p class="help" id="{id}-owner-h">{m.newOwnerHelp({ count, name: p.name })}</p>
              </div>
            {/if}
          </Confirm>
        {/snippet}
      </Lazy>
    {:else if (asking === "reset" || asking === "reset2") && askOpen}
      {@const to = asking}
      <Lazy load={resetWindow}>
        {#snippet children(ResetWindow)}
          <ResetWindow
            bind:open={askOpen}
            bind:wrong={wrongAddress}
            name={p.name}
            second={to === "reset2"}
            busy={act.isPending}
            onreset={(emailTo) => act.mutate({ person: p, to, emailTo })}
          />
        {/snippet}
      </Lazy>
    {:else if asking === "signout"}
      <Lazy load={question}>
        {#snippet children(Confirm)}
          <Confirm
            bind:open={askOpen}
            title={m.signOutAllTitle({ name: p.name })}
            action={m.signOutAll()}
            danger
            busy={act.isPending}
            onconfirm={() => act.mutate({ person: p, to: "signout" })}
          >
            <p>{m.signOutAllBody({ name: p.name })}</p>
          </Confirm>
        {/snippet}
      </Lazy>
    {/if}
  {/if}
  <!-- Apart from the page's own read: the person now open may still load, or not be there. -->
  {#if code}
    {@const made = code}
    <Lazy load={linkWindow}>
      {#snippet children(LinkWindow)}
        <LinkWindow
          code={made.code}
          name={made.person.name}
          email={made.person.email}
          invitation={made.for === "resend"}
          label={made.for === "resend"
            ? m.linkLabel({ name: made.person.name })
            : m.resetLink({ name: made.person.name })}
          onclose={() => (code = undefined)}
        />
      {/snippet}
    </Lazy>
  {/if}
</div>
