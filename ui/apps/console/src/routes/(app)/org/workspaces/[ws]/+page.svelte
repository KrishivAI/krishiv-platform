<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One workspace, `/org/workspaces/{ws}`: its state, administrators, id and host name label, its first members and
     computes, a link into it, and Rename in its menu (a merge patch with `If-Match`; a `412` says someone else changed
     it, a `409` that another workspace has the name). Making, deleting and restoring workspaces are not in this
     edition. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { kindWord, membersQuery, rolesQuery } from "#lib/access/members.ts";
  import { nameOf } from "#lib/access/name.ts";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { badgeClass, stateView } from "#lib/computes/model.ts";
  import { computesQuery } from "#lib/computes/queries.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/workspaces.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import {
    stateTone,
    stateWord,
    type Workspace,
    WORKSPACE_EVENTS,
    workspaceAll,
    workspaceNameProblem,
    workspaceNameRefusal,
    workspaceQuery,
  } from "#lib/org/model.ts";
  import { keys } from "#lib/query.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const wsId = $derived(page.params.ws ?? "");
  const one = createQuery(() => workspaceQuery(wsId));
  $effect(() => getLive()?.watch(WORKSPACE_EVENTS));
  const client = useQueryClient();
  const id = $props.id();

  const w = $derived(one.data);
  const missing = $derived(one.error instanceof ApiError && one.error.status === 404);
  const date = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
  const back = { href: resolve("/(app)/org/workspaces"), label: m.title() };

  // What is inside, once it can be opened. An organization admin who may not read one of them sees no panel for it.
  const SHOWN = 8;
  const inside = $derived({ ws: w?.name ?? "", enabled: w?.state === "active" });
  const members = createQuery(() => ({ ...membersQuery(inside.ws), enabled: inside.enabled }));
  const roles = createQuery(() => ({ ...rolesQuery(inside.ws), enabled: inside.enabled }));
  const computes = createQuery(() => ({ ...computesQuery(inside.ws), enabled: inside.enabled }));
  const denied = (e: unknown) => e instanceof ApiError && e.status === 403;
  const admins = $derived((roles.data ?? []).filter((r) => r.roles.includes("admin")));
  // A job's own compute comes and goes with its runs.
  const lasting = $derived((computes.data?.items ?? []).filter((c) => c.kind !== "job"));
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  // Rename: based on the version read when the form opened (`base`). A 412 reads the workspace again, says so and
  // bases the typed name, which stays, on that read.
  let done = $state("");
  let renaming = $state(false);
  let base = $state<Workspace | undefined>();
  let newName = $state("");
  let nameError = $state("");
  let stale = $state(false);
  // Each opening of the form has its own number; a save carries the one it was sent from.
  let opened = $state(0);
  type Rename = { workspace: Workspace; name: string; form: number };
  const rename = createMutation(() => ({
    mutationFn: async ({ workspace, name }: Rename) =>
      body(
        await api.PATCH("/api/v1/org/workspaces/{ws}", {
          params: { path: { ws: workspace.id }, header: ifMatch(workspace.version) },
          body: { name },
        }),
      ),
    onMutate: () => {
      stale = false;
      done = "";
    },
    onSuccess: (updated: Workspace, { form }: Rename) => {
      client.setQueryData(workspaceQuery(updated.id).queryKey, updated);
      // A form opened again while the save was in flight saves on top of it, not of the read before.
      if (base?.id === updated.id) base = updated;
      // The answer closes only the form that sent it, and speaks only on its own workspace's page.
      if (wsId !== updated.id) return;
      if (form === opened) renaming = false;
      done = m.renamed({ name: updated.name });
    },
    onError: async (error: unknown, { workspace }: Rename) => {
      if (!(error instanceof ApiError && error.status === 412) || wsId !== workspace.id) return;
      stale = true;
      try {
        const fresh = await client.fetchQuery({ ...workspaceQuery(workspace.id), staleTime: 0 });
        if (base?.id === fresh.id) base = fresh;
      } catch {
        // Not read again: the next save sends the old version and is refused the same way.
      }
    },
    // The list of workspaces too: its links carry the name.
    onSettled: () =>
      Promise.all([
        client.invalidateQueries({ queryKey: workspaceAll() }),
        client.invalidateQueries({ queryKey: keys.workspaces() }),
      ]),
  }));

  // Another workspace's page (same route, no remount): neither a rename draft nor its result carries over.
  $effect(() => {
    if (base !== undefined && base.id !== wsId) {
      renaming = false;
      newName = "";
      done = "";
      base = undefined;
    }
  });
  const refused = $derived(
    rename.isError ? workspaceNameRefusal(rename.error, rename.variables?.name ?? "") : undefined,
  );

  const forms = () => import("#lib/ui/forms.ts");
  function openRename() {
    if (!w) return;
    base = w;
    newName = w.name;
    nameError = "";
    stale = false;
    rename.reset();
    opened += 1;
    renaming = true;
  }

  function submitRename() {
    const from = base;
    if (!from) return;
    nameError = workspaceNameProblem(newName) ?? "";
    if (nameError) return;
    if (newName.trim() === from.name) {
      renaming = false;
      return;
    }
    rename.mutate({ workspace: from, name: newName.trim(), form: opened });
  }
</script>

<svelte:head>
  <title>{w?.name ?? m.title()} · {frame.areaOrganization()} · {frame.productName()}</title>
</svelte:head>
<div class="k-page">
  {#if missing}
    <PageHead title={m.notFoundTitle()} {back} />
    <Empty heading={2} title={m.notFoundTitle()} body={m.notFoundBody()} icon="layers">
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/org/workspaces")}>{m.backToList()}</a>{/snippet}
    </Empty>
  {:else if one.isError}
    <PageHead title={m.title()} {back} />
    <ErrorState error={one.error} onRetry={() => one.refetch()} />
  {:else if !w}
    <PageHead title={m.title()} {back} />
    <Loading lines={5} />
  {:else}
    {#snippet actions()}
      <a class="k-btn k-btn--primary" href={resolve("/(app)/w/[ws]", { ws: w.name })}>{m.open()}</a>
      <a class="k-btn" href={resolve("/(app)/w/[ws]/access", { ws: w.name })}>{frame.areaOrganization()}</a>
      <MoreMenu name={w.name}>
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
    <PageHead title={w.name} {back} actions={w.state === "active" ? actions : undefined} />

    {#if done}
      <div class="k-callout k-callout--plain" role="status"><Icon name="check" />{done}</div>
    {/if}

    <div role="group" aria-label={m.facts()}>
      <dl class="k-facts">
        <div>
          <dt>{m.colState()}</dt>
          <dd><span class="k-badge {stateTone(w.state)}">{stateWord(w.state)}</span></dd>
        </div>
        {#if roles.data}
          <div>
            <dt>{m.admins()}</dt>
            <dd>{admins.length > 0 ? admins.map(nameOf).join(", ") : m.adminsNone()}</dd>
          </div>
        {/if}
        <div>
          <dt>{m.colCreated()}</dt>
          <dd>{date.format(Date.parse(w.created_at))}</dd>
        </div>
        <div>
          <dt>{m.label()}</dt>
          <dd><code>{w.endpoint_label}</code></dd>
        </div>
        <div>
          <dt>{m.id()}</dt>
          <dd><code>{w.id}</code></dd>
        </div>
      </dl>
    </div>

    <div class="k-flow ws-parts">
      {#if inside.enabled && !denied(members.error)}
        <section class="k-panel" aria-labelledby="{id}-m">
          <div class="k-panel-head">
            <h2 id="{id}-m">{m.members()}</h2>
            {#if members.data}
              <a class="ws-all" href={resolve("/(app)/w/[ws]/access", { ws: w.name })}>
                {m.membersAll({ count: members.data.length })}
              </a>
            {/if}
          </div>
          <div class="k-panel-body">
            {#if members.isPending}
              <Loading lines={2} />
            {:else if members.isError}
              <ErrorState read error={members.error} onRetry={() => members.refetch()} />
            {:else if members.data.length === 0}
              <p class="muted">{m.membersNone()}</p>
            {:else}
              <ul class="ws-list">
                {#each members.data.slice(0, SHOWN) as member (member.id)}
                  <li><span>{member.name}</span><span class="muted">{kindWord(member.principal.kind)}</span></li>
                {/each}
              </ul>
            {/if}
          </div>
        </section>
      {/if}

      {#if inside.enabled && !denied(computes.error)}
        <section class="k-panel" aria-labelledby="{id}-c">
          <div class="k-panel-head">
            <h2 id="{id}-c">{m.computes()}</h2>
            {#if computes.data}
              <a class="ws-all" href={resolve("/(app)/w/[ws]/computes", { ws: w.name })}>{m.computesAll()}</a>
            {/if}
          </div>
          <div class="k-panel-body">
            {#if computes.isPending}
              <Loading lines={2} />
            {:else if computes.isError}
              <ErrorState read error={computes.error} onRetry={() => computes.refetch()} />
            {:else if lasting.length === 0}
              <p class="muted">{m.computesNone()}</p>
            {:else}
              <ul class="ws-list">
                {#each lasting.slice(0, SHOWN) as c (c.id)}
                  {@const view = stateView(c.state)}
                  <li>
                    <a href={resolve("/(app)/w/[ws]/computes/[compute]", { ws: w.name, compute: c.id })}>{c.name}</a>
                    <span class={badgeClass(view.tone)}>{view.word}</span>
                  </li>
                {/each}
              </ul>
            {/if}
          </div>
        </section>
      {/if}
    </div>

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
                  <Icon name="warn" />{m.renameStale({ name: w.name })}
                </div>
              {:else if refused}
                <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{refused}</div>
              {:else if rename.isError}
                <ErrorState error={rename.error} title={m.renameFailed({ reason: reason(rename.error) })} />
              {/if}
            {/snippet}
            <ui.Field label={m.nameLabel()} hint={m.nameHint()} help={m.nameHelp()} error={nameError}>
              {#snippet control(at)}
                <input class="k-input" {...at} bind:value={newName} autocomplete="off" spellcheck="false" />
              {/snippet}
            </ui.Field>
          </ui.FormDialog>
        {/snippet}
      </Lazy>{/if}
  {/if}
</div>

<style>
  .ws-parts {
    margin-bottom: var(--space-6);
  }
  .ws-all {
    margin-left: auto;
  }
  .ws-list {
    display: grid;
    gap: var(--space-2);
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .ws-list li {
    display: flex;
    justify-content: space-between;
    gap: var(--space-3);
  }
  .ws-list li > :first-child {
    min-width: 0;
    overflow-wrap: anywhere;
  }
  /* A short compute name is still a full touch target. */
  @media (pointer: coarse), (max-width: 767px) {
    .ws-list li > a:first-child {
      min-width: 44px;
    }
  }
</style>
