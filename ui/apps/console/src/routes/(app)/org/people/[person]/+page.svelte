<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One person of the organization, `/org/people/{person}` ( section 3.1, wireframe person.html; identity section 5,
     section 6a): state, email, when added and the last sign-in; Rename (a merge patch with `If-Match`, a `412` says someone
     else changed the person); their teams (each linked to its page) and their direct workspace roles; what they own; Suspend (asking who takes
     over what they own, or nobody), Restore, Resend for an invited person; Reset sign-in (the reset link shown once)
     and Sign out everywhere. The API lists neither another person's sessions nor their tokens, and has no Remove:
     the page says the first and leaves the second out. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { PEOPLE_TEAM_EVENTS } from "#lib/people/state.ts";
  import { tick } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { SECRET } from "#lib/api/secret.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as frame from "#lib/i18n/gen/frame.ts";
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
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  const personId = $derived(page.params.person ?? "");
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
  let renaming = $state(false);
  let base = $state<Person | undefined>();
  let newName = $state("");
  let nameError = $state("");
  let stale = $state(false);
  let nameInput: HTMLInputElement | undefined = $state();
  // Each opening of the form has its own number; a save carries the one it was sent from.
  let opened = 0;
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

  async function openRename() {
    if (!p) return;
    base = p;
    newName = p.name;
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
    rename.mutate({ person: from, name: newName.trim(), form: opened });
  }

  // The actions. Suspend, Reset sign-in and Sign out everywhere ask first; Restore and Resend do not.
  type Action = "suspend" | "restore" | "resend" | "reset" | "signout";
  type Act = { person: Person; to: Action; reassign?: string };
  let asking = $state<Action | undefined>();
  let askOpen = $state(false);
  // Suspend's new owner: "" keeps the person as owner (the request sends no `reassign_to`).
  let reassignTo = $state("");
  let done = $state("");
  let failed = $state<unknown>();
  // The new owner a refused Suspend named, for its refusal's words.
  let failedTarget = $state<string | undefined>();
  let code = $state<{ for: "resend" | "reset"; code: OneUseCode } | undefined>();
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
      if ((to === "resend" || to === "reset") && answer) {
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
  <nav class="k-crumbs" aria-label={m.crumbs()}>
    <a href={resolve("/(app)/org/people")}>{m.title()}</a><span>{p?.name ?? ""}</span>
  </nav>
  {#if missing}
    <div class="k-page-head"><h1>{m.notFoundTitle()}</h1></div>
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="users">
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/org/people")}>{m.backToList()}</a>{/snippet}
    </Empty>
  {:else if one.isError}
    <div class="k-page-head"><h1>{m.title()}</h1></div>
    <ErrorState error={one.error} onRetry={() => one.refetch()} />
  {:else if !p}
    <Loading lines={5} />
  {:else}
    {@const tone = stateTone(p.state)}
    <div class="obj-head">
      <span class="ic" aria-hidden="true"><Icon name="user" /></span>
      <div>
        <h1>
          {p.name}{#if self}<span class="muted">{m.youAfterName()}</span>{/if}
        </h1>
        <div class="meta" role="group" aria-label={m.personMeta()}>
          <span class="k-badge {tone === 'plain' ? 'k-badge--nodot' : `k-badge--${tone}`}">{stateWord(p.state)}</span>
          {#if p.needs_reset}<span class="k-badge k-badge--warn k-badge--nodot">{m.needsReset()}</span>{/if}
          <span>{p.email}</span>
          <span>{m.addedOn({ date: date.format(Date.parse(p.created_at)) })}</span>
          <span>{m.signedIn({ when: lastSignIn(p, now, date) })}</span>
        </div>
      </div>
      <div class="actions">
        {#if !renaming}<button class="k-btn" onclick={openRename}>{m.rename()}</button>{/if}
        {#if p.state === "pending"}
          <button class="k-btn" disabled={act.isPending} onclick={() => act.mutate({ person: p, to: "resend" })}>
            {m.resend()}
          </button>
        {/if}
        {#if p.state === "deactivated"}
          <button class="k-btn" disabled={act.isPending} onclick={() => act.mutate({ person: p, to: "restore" })}>
            {m.restore()}
          </button>
        {:else if !self}
          <button class="k-btn" disabled={act.isPending} onclick={() => ask("suspend")}>
            <Icon name="lock" />{m.suspend()}
          </button>
        {/if}
      </div>
    </div>

    {#if done}
      <div class="k-callout k-callout--plain" role="status"><Icon name="check" />{done}</div>
    {/if}
    {#if failed}
      {@const refused = refusal(failed, p.name, { target: failedTarget, wsName })}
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
          <p>{code.for === "reset" ? m.resetDone({ name: p.name }) : m.resent({ name: p.name })}</p>
          <span class="p-link-row">
            <input
              class="k-input mono"
              readonly
              value={code.code.url}
              aria-label={code.for === "reset" ? m.resetLink({ name: p.name }) : m.linkLabel({ name: p.name })}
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

    {#if renaming}
      <form class="k-card p-form stack" onsubmit={submitRename} aria-labelledby="{id}-r" novalidate>
        <h2 id="{id}-r">{m.rename()}</h2>
        {#if stale}
          <div class="k-callout k-callout--warn" role="alert">
            <Icon name="warn" />{m.renameStale({ name: p.name })}
          </div>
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
            aria-invalid={nameError ? "true" : undefined}
            aria-describedby={nameError ? `${id}-name-e` : undefined}
          />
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

    <div class="cols2">
      <section class="k-panel" aria-labelledby="{id}-t">
        <div class="k-panel-head"><h2 id="{id}-t">{m.teams()}</h2></div>
        <div class="k-panel-body">
          {#if p.teams.length === 0}
            <p class="muted">{m.noTeams()}</p>
          {:else}
            <ul class="p-roles" aria-label={m.teamsLabel({ name: p.name })}>
              {#each [...p.teams].sort((a, b) => a.name.localeCompare(b.name)) as t (t.id)}<li>
                  <a href={resolve("/(app)/org/teams/[team]", { team: t.id })}>{t.name}</a>
                </li>{/each}
            </ul>
          {/if}
        </div>
      </section>
      <section class="k-panel" aria-labelledby="{id}-w">
        <div class="k-panel-head"><h2 id="{id}-w">{m.workspaces()}</h2></div>
        <div class="k-panel-body stack">
          {#if p.workspaces.length === 0}
            <p class="muted">{m.noWorkspaces()}</p>
          {:else}
            <ul class="p-roles">
              {#each [...p.workspaces].sort((a, b) => a.name.localeCompare(b.name)) as w (w.id)}
                <li>
                  <a href={resolve("/(app)/w/[ws]/access/[principal]", { ws: w.name, principal: p.id })}>
                    {m.workspaceRole({ workspace: w.name, role: w.role })}
                  </a>
                </li>
              {/each}
            </ul>
            <p class="muted">{m.workspacesNote()}</p>
          {/if}
        </div>
      </section>
    </div>

    <section class="k-panel p-section" aria-labelledby="{id}-o">
      <div class="k-panel-head">
        <h2 id="{id}-o">{m.owned()}</h2>
        {#if owned.data && owned.data.length > 0}
          <span class="muted">{m.ownedCount({ count: owned.data.length })}</span>
        {/if}
      </div>
      {#if owned.isPending}
        <div class="k-panel-body"><Loading lines={2} /></div>
      {:else if owned.isError}
        <div class="k-panel-body"><ErrorState error={owned.error} onRetry={() => owned.refetch()} /></div>
      {:else if owned.data.length === 0}
        <div class="k-panel-body"><p class="muted">{m.noOwned()}</p></div>
      {:else}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div
          class="k-grid-wrap k-grid-wrap--bare"
          tabindex="0"
          role="region"
          aria-label={m.ownedLabel({ name: p.name })}
        >
          <table class="k-grid k-grid--cards">
            <thead>
              <tr><th>{m.colName()}</th><th>{m.colKind()}</th><th>{m.colWorkspace()}</th></tr>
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
                  <td data-label={m.colWorkspace()}>{ws ?? o.workspace}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>

    <section class="k-panel p-section" aria-labelledby="{id}-s">
      <div class="k-panel-head"><h2 id="{id}-s">{m.signIn()}</h2></div>
      <div class="k-panel-body stack">
        <p class="muted">{m.signInNote()}</p>
        {#if !self}
          <div class="p-form-actions">
            <button class="k-btn" disabled={act.isPending} onclick={() => ask("signout")}>{m.signOutAll()}</button>
            {#if p.state !== "pending"}
              <button class="k-btn" disabled={act.isPending} onclick={() => ask("reset")}>{m.resetSignIn()}</button>
            {/if}
          </div>
        {/if}
      </div>
    </section>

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
            <select id="{id}-owner" class="k-select" bind:value={reassignTo} aria-describedby="{id}-owner-h">
              <option value="">{m.keepOwner({ name: p.name })}</option>
              {#each owners as o (o.id)}<option value={o.id}>{o.name} ({o.email})</option>{/each}
            </select>
            <p class="help" id="{id}-owner-h">{m.newOwnerHelp({ count, name: p.name })}</p>
          </div>
        {/if}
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
