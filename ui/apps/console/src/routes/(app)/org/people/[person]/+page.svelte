<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One person of the organization, `/org/people/{person}`: state, email, when added and the last sign-in; their
     direct workspace roles, their teams and what they own, each a tab (`?tab=`). Rename (a merge patch with
     `If-Match`; a `412` says someone else changed the person) opens in a dialog. Resend, for an invited person, is a
     button; Sign out everywhere, Reset second step and Reset sign-in (each shows its link once), Restore and Suspend
     (asking who takes over what they own, or nobody) are in the menu. The API has no Remove. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { PEOPLE_TEAM_EVENTS, roleWord } from "#lib/people/state.ts";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { SECRET } from "#lib/api/secret.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/people.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import "#lib/people/people.css";
  import {
    kindWord,
    lastSignIn,
    nameProblem,
    newOwners,
    type OneUseCode,
    ownedQuery,
    peopleQuery,
    type Person,
    personQuery,
    refusal,
    stateTone,
    stateWord,
  } from "#lib/people/model.ts";
  import { keys } from "#lib/query.ts";
  import { meQuery, workspacesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const several = $derived(severalWorkspaces() === true);

  const personId = $derived(page.params.person ?? "");
  const tab = $derived.by(() => {
    const asked = page.url.searchParams.get("tab");
    return asked === "teams" || asked === "owned" ? asked : "workspaces";
  });
  const back = $derived({ href: resolve("/(app)/org/people"), label: m.title() });
  const one = createQuery(() => personQuery(personId));
  $effect(() => getLive()?.watch(PEOPLE_TEAM_EVENTS));
  const owned = createQuery(() => ownedQuery(personId));
  const me = createQuery(meQuery);
  const workspaces = createQuery(workspacesQuery);
  const client = useQueryClient();
  const id = $props.id();

  const p = $derived(one.data);
  const self = $derived(p !== undefined && p.id === me.data?.id);
  const missing = $derived(one.error instanceof ApiError && one.error.status === 404);
  const date = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
  // The clock "Today" / "Yesterday" read: a minute tick, so they move past midnight while the page is open.
  let now = $state(new Date());
  $effect(() => {
    const tick = setInterval(() => (now = new Date()), 60_000);
    return () => clearInterval(tick);
  });
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));
  // An owned object's workspace by id, for its name and the link to it; one the first page of workspaces does not hold
  // shows its id.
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
  type Act = { person: Person; to: Action; reassign?: string };
  let asking = $state<Action | undefined>();
  let askOpen = $state(false);
  // Suspend's new owner: "" keeps the person as owner (the request sends no `reassign_to`).
  let reassignTo = $state("");
  let done = $state("");
  let failed = $state<unknown>();
  // The new owner a refused Suspend named, for its refusal's words.
  let failedTarget = $state<string | undefined>();
  let code = $state<{ for: "resend" | "reset2" | "reset"; code: OneUseCode } | undefined>();
  /** What the callout with the link says was done. */
  function linkSaid(to: "resend" | "reset2" | "reset", name: string): string {
    if (to === "reset2") return m.resetSecondDone({ name });
    return to === "reset" ? m.resetDone({ name }) : m.resent({ name });
  }
  let copied = $state(false);
  // Another person's page: a link, a notice or a failure shown for the last person never carries over.
  let shownFor: string | undefined;
  $effect(() => {
    const current = personId;
    if (shownFor !== undefined && current !== shownFor) {
      done = "";
      failed = undefined;
      code = undefined;
      copied = false;
    }
    shownFor = current;
  });
  const others = createQuery(() => ({ ...peopleQuery(), enabled: asking === "suspend" }));
  const owners = $derived(p ? newOwners(others.data ?? [], p.id) : []);

  // A resend or reset answers a one-use link: shown once in `code`, kept in no mutation (#lib/api/secret.ts).
  const act = createMutation(() => ({
    ...SECRET,
    mutationFn: async ({ person, to, reassign }: Act) => {
      const path = { params: { path: { person: person.id } } };
      if (to === "suspend")
        body(
          await api.POST("/api/v1/org/people/{person}:deactivate", {
            ...path,
            body: reassign ? { reassign_to: reassign } : {},
          }),
        );
      else if (to === "restore") body(await api.POST("/api/v1/org/people/{person}:reactivate", path));
      else if (to === "resend") return body(await api.POST("/api/v1/org/people/{person}:reinvite", path));
      else if (to === "reset2") return body(await api.POST("/api/v1/org/people/{person}:reset-second-step", path));
      else if (to === "reset") return body(await api.POST("/api/v1/org/people/{person}:reset-credentials", path));
      else await api.POST("/api/v1/org/people/{person}/sessions:revoke-all", path);
      return undefined;
    },
    onMutate: () => {
      failed = undefined;
      done = "";
      code = undefined;
    },
    onSuccess: (answer: OneUseCode | undefined, { person, to }: Act) => {
      askOpen = false;
      if ((to === "resend" || to === "reset2" || to === "reset") && answer) {
        code = { for: to, code: answer };
        copied = false;
      } else if (to === "suspend") done = m.suspended({ name: person.name });
      else if (to === "restore") done = m.restored({ name: person.name });
      else if (to === "signout") done = m.signedOutAll({ name: person.name });
      act.reset();
    },
    onError: (error: unknown, { reassign }: Act) => {
      askOpen = false;
      failed = error;
      failedTarget = reassign === undefined ? undefined : owners.find((o) => o.id === reassign)?.name;
    },
    onSettled: () => client.invalidateQueries({ queryKey: keys.personAll() }),
  }));

  function ask(to: Action) {
    asking = to;
    reassignTo = "";
    askOpen = true;
  }

  async function copy(text: string) {
    try {
      await navigator.clipboard.writeText(text);
      copied = true;
    } catch {
      // No clipboard: the link is in the box to select by hand.
    }
  }
</script>

<svelte:head>
  <title>{p?.name ?? m.title()} · {frame.areaOrganization()} · {frame.productName()}</title>
</svelte:head>
<div class="k-page">
  {#if missing}
    <PageHead title={m.notFoundTitle()} {back} />
    <Empty heading={2} title={m.notFoundTitle()} body={m.notFoundBody()} icon="users">
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/org/people")}>{m.backToList()}</a>{/snippet}
    </Empty>
  {:else if one.isError}
    <PageHead title={m.title()} {back} />
    <ErrorState error={one.error} onRetry={() => one.refetch()} />
  {:else if !p}
    <PageHead title={m.title()} {back} />
    <Loading lines={5} />
  {:else}
    {@const tone = stateTone(p.state)}
    <PageHead
      title={self ? `${p.name}${m.youAfterName()}` : p.name}
      {back}
      help={m.workspacesNote()}
      tabsLabel={several ? m.views() : m.viewsOnly()}
    >
      {#snippet badge()}
        <span class="k-badge {tone === 'plain' ? 'k-badge--nodot' : `k-badge--${tone}`}">{stateWord(p.state)}</span>
        {#if p.needs_reset}<span class="k-badge k-badge--warn k-badge--nodot">{m.needsReset()}</span>{/if}
      {/snippet}
      {#snippet actions()}
        {#if p.state === "pending"}
          <button class="k-btn" disabled={act.isPending} onclick={() => act.mutate({ person: p, to: "resend" })}>
            {m.resend()}
          </button>
        {/if}
        <MoreMenu name={p.name}>
          {#snippet items(close)}
            {@const item = (run: () => void) => () => {
              close();
              run();
            }}
            <button type="button" role="menuitem" onclick={item(openRename)}>{m.rename()}</button>
            {#if !self}
              <button type="button" role="menuitem" disabled={act.isPending} onclick={item(() => ask("signout"))}>
                {m.signOutAll()}
              </button>
              {#if p.state !== "pending"}
                <button type="button" role="menuitem" disabled={act.isPending} onclick={item(() => ask("reset2"))}>
                  {m.resetSecondStep()}
                </button>
                <button type="button" role="menuitem" disabled={act.isPending} onclick={item(() => ask("reset"))}>
                  {m.resetSignIn()}
                </button>
              {/if}
            {/if}
            {#if p.state === "deactivated"}
              <button
                type="button"
                role="menuitem"
                disabled={act.isPending}
                onclick={item(() => act.mutate({ person: p, to: "restore" }))}
              >
                {m.restore()}
              </button>
            {:else if !self}
              <button
                type="button"
                role="menuitem"
                class="danger"
                disabled={act.isPending}
                onclick={item(() => ask("suspend"))}
              >
                {m.suspend()}
              </button>
            {/if}
          {/snippet}
        </MoreMenu>
      {/snippet}
      {#snippet tabs()}
        {@const here = resolve("/(app)/org/people/[person]", { person: personId })}
        <a class="k-tab" href={here} aria-current={tab === "workspaces" ? "page" : undefined}>
          {several ? m.workspaces() : m.role()}
        </a>
        <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- `here` is resolved -->
        <a class="k-tab" href="{here}?tab=teams" aria-current={tab === "teams" ? "page" : undefined}>{m.teams()}</a>
        <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- `here` is resolved -->
        <a class="k-tab" href="{here}?tab=owned" aria-current={tab === "owned" ? "page" : undefined}>{m.owned()}</a>
      {/snippet}
    </PageHead>

    {#if done}
      <div class="k-callout k-callout--plain" role="status"><Icon name="check" />{done}</div>
    {/if}
    {#if failed}
      {@const refused = refusal(failed, p.name, { target: failedTarget, wsName, named: several })}
      {#if refused}
        <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{refused}</div>
      {:else}
        <ErrorState error={failed} title={m.actionFailedPerson({ name: p.name, reason: reason(failed) })} />
      {/if}
    {/if}
    {#if code}
      <div class="k-callout k-callout--ok p-links" role="status">
        <Icon name="check" />
        <div class="stack">
          <p>{linkSaid(code.for, p.name)}</p>
          <span class="p-link-row">
            <input
              class="k-input mono"
              readonly
              value={code.code.url}
              aria-label={code.for === "resend" ? m.linkLabel({ name: p.name }) : m.resetLink({ name: p.name })}
              onfocus={(e) => e.currentTarget.select()}
            />
            <button class="k-btn" onclick={() => code && copy(code.code.url)}>
              <Icon name={copied ? "check" : "copy"} />{copied ? m.copied() : m.copy()}
            </button>
          </span>
          <p class="muted">{m.resetExpires({ date: date.format(Date.parse(code.code.expires_at)) })}</p>
          <div class="p-form-actions">
            <button class="k-btn k-btn--ghost" onclick={() => (code = undefined)}>{m.done()}</button>
          </div>
        </div>
      </div>
    {/if}

    <div role="group" aria-label={m.personMeta()}>
      <dl class="k-facts">
        <div>
          <dt>{m.email()}</dt>
          <dd>{p.email}</dd>
        </div>
        <div>
          <dt>{m.addedLabel()}</dt>
          <dd>{date.format(Date.parse(p.created_at))}</dd>
        </div>
        <div>
          <dt>{m.colSignIn()}</dt>
          <dd>{lastSignIn(p, now, date)}</dd>
        </div>
      </dl>
    </div>

    {#if tab === "workspaces"}
      {#if p.workspaces.length === 0}
        <p class="muted">{several ? m.noWorkspaces() : m.noRole()}</p>
      {:else}
        <ul class="p-roles" aria-label={several ? m.workspacesLabel({ name: p.name }) : m.roleLabel({ name: p.name })}>
          {#each [...p.workspaces].sort((a, b) => a.name.localeCompare(b.name)) as w (w.id)}
            <li>
              <a href={resolve("/(app)/w/[ws]/access/[principal]", { ws: w.name, principal: p.id })}>
                {several ? m.workspaceRole({ workspace: w.name, role: roleWord(w.role) }) : roleWord(w.role)}
              </a>
            </li>
          {/each}
        </ul>
      {/if}
    {:else if tab === "teams"}
      {#if p.teams.length === 0}
        <p class="muted">{m.noTeams()}</p>
      {:else}
        <ul class="p-roles" aria-label={m.teamsLabel({ name: p.name })}>
          {#each [...p.teams].sort((a, b) => a.name.localeCompare(b.name)) as t (t.id)}
            <li><a href={resolve("/(app)/org/teams/[team]", { team: t.id })}>{t.name}</a></li>
          {/each}
        </ul>
      {/if}
    {:else if owned.isPending}
      <Loading lines={2} />
    {:else if owned.isError}
      <ErrorState error={owned.error} onRetry={() => owned.refetch()} />
    {:else if owned.data.length === 0}
      <p class="muted">{m.noOwned()}</p>
    {:else}
      <p class="muted">{m.ownedCount({ count: owned.data.length })}</p>
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap k-grid-wrap--bare" tabindex="0" role="region" aria-label={m.ownedLabel({ name: p.name })}>
        <table class="k-grid k-grid--cards">
          <thead>
            <tr>
              <th>{m.colName()}</th><th>{m.colKind()}</th>{#if several}<th>{m.colWorkspace()}</th>{/if}
            </tr>
          </thead>
          <tbody>
            {#each owned.data as o (o.id)}
              {@const ws = wsName(o.workspace)}
              <tr>
                <td class="lead" data-label={m.colName()}>
                  {#if o.kind === "compute" && ws}
                    <a href={resolve("/(app)/w/[ws]/computes/[compute]", { ws, compute: o.name })}>{o.name}</a>
                  {:else}
                    {o.name}
                  {/if}
                </td>
                <td data-label={m.colKind()}>{kindWord(o.kind)}</td>
                {#if several}<td data-label={m.colWorkspace()}>{ws ?? o.workspace}</td>{/if}
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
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
    {:else if asking === "reset2"}
      <Confirm
        bind:open={askOpen}
        title={m.resetSecondTitle({ name: p.name })}
        action={m.resetSecondStep()}
        danger
        busy={act.isPending}
        onconfirm={() => act.mutate({ person: p, to: "reset2" })}
      >
        <p>{m.resetSecondBody()}</p>
      </Confirm>
    {:else if asking === "reset"}
      <Confirm
        bind:open={askOpen}
        title={m.resetTitle({ name: p.name })}
        action={m.resetSignIn()}
        danger
        busy={act.isPending}
        onconfirm={() => act.mutate({ person: p, to: "reset" })}
      >
        <p>{m.resetBody()}</p>
      </Confirm>
    {:else if asking === "signout"}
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
    {/if}
  {/if}
</div>
