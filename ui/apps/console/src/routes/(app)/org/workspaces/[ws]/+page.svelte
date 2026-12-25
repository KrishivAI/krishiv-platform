<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One workspace, `/org/workspaces/{ws}`: its state, id, host name label and when it was created, a link into it, and
     Rename (a merge patch with `If-Match`; a `412` says someone else changed it, a `409` that another workspace has
     the name). Making, deleting and restoring workspaces are not in this edition. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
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
  import "#lib/people/people.css";
  import "#lib/profile/profile.css";
  import { keys } from "#lib/query.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  const wsId = $derived(page.params.ws ?? "");
  const one = createQuery(() => workspaceQuery(wsId));
  $effect(() => getLive()?.watch(WORKSPACE_EVENTS));
  const client = useQueryClient();
  const id = $props.id();

  const w = $derived(one.data);
  const missing = $derived(one.error instanceof ApiError && one.error.status === 404);
  const date = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  // Rename: based on the version read when the form opened (`base`). A 412 reads the workspace again, says so and
  // bases the typed name, which stays, on that read.
  let done = $state("");
  let renaming = $state(false);
  let base = $state<Workspace | undefined>();
  let newName = $state("");
  let nameError = $state("");
  let stale = $state(false);
  let nameInput: HTMLInputElement | undefined = $state();
  // Each opening of the form has its own number; a save carries the one it was sent from.
  let opened = 0;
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

  async function openRename() {
    if (!w) return;
    base = w;
    newName = w.name;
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
    nameError = workspaceNameProblem(newName) ?? "";
    if (nameError) {
      nameInput?.focus();
      return;
    }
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
  <nav class="k-crumbs" aria-label={m.crumbs()}>
    <a href={resolve("/(app)/org/workspaces")}>{m.title()}</a><span>{w?.name ?? ""}</span>
  </nav>
  {#if missing}
    <div class="k-page-head"><h1>{m.notFoundTitle()}</h1></div>
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="layers">
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/org/workspaces")}>{m.backToList()}</a>{/snippet}
    </Empty>
  {:else if one.isError}
    <div class="k-page-head"><h1>{m.title()}</h1></div>
    <ErrorState error={one.error} onRetry={() => one.refetch()} />
  {:else if !w}
    <Loading lines={5} />
  {:else}
    <div class="obj-head">
      <span class="ic" aria-hidden="true"><Icon name="layers" /></span>
      <div><h1>{w.name}</h1></div>
      {#if w.state === "active"}
        <div class="actions">
          {#if !renaming}<button class="k-btn" onclick={openRename}>{m.rename()}</button>{/if}
          <a class="k-btn" href={resolve("/(app)/w/[ws]", { ws: w.name })}>{m.open()}</a>
        </div>
      {/if}
    </div>

    {#if done}
      <div class="k-callout k-callout--plain" role="status"><Icon name="check" />{done}</div>
    {/if}

    {#if renaming}
      <form class="k-card p-form stack" onsubmit={submitRename} aria-labelledby="{id}-r" novalidate>
        <h2 id="{id}-r">{m.rename()}</h2>
        {#if stale}
          <div class="k-callout k-callout--warn" role="alert">
            <Icon name="warn" />{m.renameStale({ name: w.name })}
          </div>
        {:else if refused}
          <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{refused}</div>
        {:else if rename.isError}
          <ErrorState error={rename.error} title={m.renameFailed({ reason: reason(rename.error) })} />
        {/if}
        <div class="k-field" class:k-field--error={nameError}>
          <label for="{id}-name">{m.nameLabel()}</label>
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

    <section class="k-panel p-section" aria-labelledby="{id}-f">
      <div class="k-panel-head"><h2 id="{id}-f">{m.facts()}</h2></div>
      <div class="k-panel-body">
        <dl class="p-facts">
          <dt>{m.colState()}</dt>
          <dd><span class="k-badge {stateTone(w.state)}">{stateWord(w.state)}</span></dd>
          <dt>{m.colCreated()}</dt>
          <dd>{date.format(Date.parse(w.created_at))}</dd>
          <dt>{m.id()}</dt>
          <dd><code>{w.id}</code></dd>
          <dt>{m.label()}</dt>
          <dd><code>{w.endpoint_label}</code></dd>
        </dl>
      </div>
    </section>
  {/if}
</div>
