<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Grants of one object, of everyone or of one principal (and its teams): where each row comes from; a direct grant is
     removed here (asks first), an inherited or role row is not. Grant gives a member one verb on the object. `fixed`:
     the page names the object (a catalog page), so there is no object field; `manage` false hides grant and revoke
     (a person without MANAGE; the server refuses them anyway). -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/access.ts";
  import { keys } from "#lib/query.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import {
    type Grant,
    grantsQuery,
    membersQuery,
    nameOf,
    objectRef,
    sourceWord,
    VERBS,
    verbWord,
    warningText,
  } from "./model.ts";

  let {
    ws,
    object,
    prefill,
    onobject,
    fixed = false,
    manage = true,
  }: {
    ws: string;
    object: string;
    prefill?: { grantee: string; verb: string } | undefined;
    onobject?: ((object: string) => void) | undefined;
    fixed?: boolean;
    manage?: boolean;
  } = $props();
  const id = $props.id();
  const client = useQueryClient();
  const members = createQuery(() => membersQuery(ws));
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  let typed = $state(untrack(() => object));
  let objectError = $state("");
  let objectInput: HTMLInputElement | undefined = $state();
  let filter = $state("");
  const grants = createQuery(() => grantsQuery(ws, object, filter));
  const missing = $derived(grants.error instanceof ApiError && grants.error.status === 404);

  function show(e: SubmitEvent) {
    e.preventDefault();
    const ref = objectRef(typed);
    objectError = ref === undefined ? m.objectRequired() : "";
    if (ref === undefined) objectInput?.focus();
    else onobject?.(ref);
  }

  let done = $state("");
  const refresh = () => client.invalidateQueries({ queryKey: keys.grantAll(ws) });

  let who = $state(untrack(() => prefill?.grantee ?? ""));
  let verb = $state<string>(untrack(() => prefill?.verb ?? "READ"));
  let createKind = $state("");
  let whoError = $state("");
  let kindError = $state("");
  let whoSelect: HTMLSelectElement | undefined = $state();
  let kindInput: HTMLInputElement | undefined = $state();
  type Change = { grantee: string; name: string; verb: string; kind: string };
  const change = ({ grantee, verb, kind }: Change) => ({
    object,
    grantee,
    verbs: [verb],
    ...(verb === "CREATE" ? { kind } : {}),
  });
  const give = createMutation(() => ({
    mutationFn: async (c: Change) =>
      body(await api.POST("/api/v1/w/{ws}/grants", { params: { path: { ws } }, body: change(c) })),
    onMutate: () => {
      done = "";
    },
    onSuccess: (_: unknown, c: Change) => {
      done = m.granted({ verb: verbWord(c.verb, c.kind), name: c.name });
      createKind = "";
    },
    onSettled: refresh,
  }));
  function submitGrant(e: SubmitEvent) {
    e.preventDefault();
    const kind = verb === "CREATE" ? createKind.trim() : "";
    whoError = who === "" ? m.grantWhoRequired() : "";
    kindError = verb === "CREATE" && kind === "" ? m.createKindRequired() : "";
    if (whoError) whoSelect?.focus();
    else if (kindError) kindInput?.focus();
    else
      give.mutate({
        grantee: who,
        name: members.data?.find((mb) => mb.id === who)?.name ?? who,
        verb,
        kind,
      });
  }

  let revoking = $state<Change | undefined>();
  let revokeOpen = $state(false);
  const revoke = createMutation(() => ({
    mutationFn: async (c: Change) => {
      await api.DELETE("/api/v1/w/{ws}/grants", { params: { path: { ws } }, body: change(c) });
    },
    onMutate: () => {
      done = "";
    },
    onSuccess: (_: void, c: Change) => {
      done = m.revoked({ verb: verbWord(c.verb, c.kind), name: c.name });
    },
    onSettled: () => {
      revokeOpen = false;
      return refresh();
    },
  }));
  function askRevoke(g: Grant) {
    revoking = { grantee: g.grantee.id, name: nameOf(g.grantee), verb: g.verb, kind: g.kind };
    revokeOpen = true;
  }
  const sourceKey = (g: Grant) => `${g.grantee.id} ${g.verb} ${g.kind} ${JSON.stringify(g.source)}`;
</script>

<form class="stack" onsubmit={show} novalidate>
  <div class="a-form-row">
    {#if !fixed}
      <div class="k-field" class:k-field--error={objectError}>
        <label for="{id}-o">{m.object()}</label>
        <input
          id="{id}-o"
          class="k-input mono"
          bind:this={objectInput}
          bind:value={typed}
          autocomplete="off"
          spellcheck="false"
          aria-invalid={objectError ? "true" : undefined}
          aria-describedby={objectError ? `${id}-o-e ${id}-o-h` : `${id}-o-h`}
        />
        <p class="help" id="{id}-o-h">{m.objectHelp()}</p>
        {#if objectError}<p class="k-field-msg" id="{id}-o-e">{objectError}</p>{/if}
      </div>
    {/if}
    <div class="k-field">
      <label for="{id}-f">{m.grantee()}</label>
      <span class="k-select-wrap">
        <select id="{id}-f" class="k-select" bind:value={filter}>
          <option value="">{m.granteeAny()}</option>
          {#each members.data ?? [] as mb (mb.id)}<option value={mb.id}>{mb.name}</option>{/each}
        </select><Icon name="cd" small />
      </span>
    </div>
  </div>
  {#if !fixed}<div class="a-actions"><button class="k-btn k-btn--primary">{m.show()}</button></div>{/if}
</form>

{#if done}
  <div class="k-callout k-callout--plain" role="status"><Icon name="check" />{done}</div>
{/if}
{#if revoke.isError && revoke.variables}
  <ErrorState
    error={revoke.error}
    title={m.revokeFailed({
      verb: verbWord(revoke.variables.verb, revoke.variables.kind),
      name: revoke.variables.name,
      reason: reason(revoke.error),
    })}
  />
{/if}

{#if object === ""}
  <Empty title={m.grantsEmptyTitle()} body={m.grantsEmptyBody()} icon="shield" />
{:else if grants.isPending}
  <Loading lines={3} />
{:else if missing}
  <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{m.grantNotFound({ object })}</div>
{:else if grants.isError}
  <ErrorState read error={grants.error} onRetry={() => grants.refetch()} />
{:else}
  {#if grants.data.owner}<p>{m.owner({ name: nameOf(grants.data.owner) })}</p>{/if}
  {#each grants.data.warnings as w (`${w.code} ${w.grantee.id}`)}
    <div class="k-callout k-callout--warn"><Icon name="warn" />{warningText(w)}</div>
  {/each}
  {#if grants.data.items.length === 0}
    <p class="muted">{m.noGrants()}</p>
  {:else}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.grantsLabel({ object })}>
      <table class="k-grid k-grid--cards">
        <thead>
          <tr>
            <th>{m.colGrantee()}</th>
            <th>{m.colVerb()}</th>
            <th>{m.colSource()}</th>
            {#if manage}<th><span class="sr-only">{m.colActions()}</span></th>{/if}
          </tr>
        </thead>
        <tbody>
          {#each grants.data.items as g (sourceKey(g))}
            {@const word = verbWord(g.verb, g.kind)}
            <tr>
              <td class="lead" data-label={m.colGrantee()}>{nameOf(g.grantee)}</td>
              <td data-label={m.colVerb()}>{word}</td>
              <td data-label={m.colSource()}>{sourceWord(g.source)}</td>
              {#if manage}
                <td data-label={m.colActions()}>
                  {#if g.source === "direct"}
                    <button
                      class="k-btn k-btn--sm"
                      aria-label={m.revokeName({ verb: word, name: nameOf(g.grantee) })}
                      disabled={revoke.isPending}
                      onclick={() => askRevoke(g)}
                    >
                      {m.revoke()}
                    </button>
                  {/if}
                </td>
              {/if}
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}

  {#if manage}
    <form class="k-card stack" onsubmit={submitGrant} aria-labelledby="{id}-g" novalidate>
      <h2 id="{id}-g">{m.grantTitle({ object })}</h2>
      {#if give.isError && give.variables}
        <ErrorState
          error={give.error}
          title={m.grantFailed({
            verb: verbWord(give.variables.verb, give.variables.kind),
            name: give.variables.name,
            reason: reason(give.error),
          })}
        />
      {/if}
      <div class="a-form-row">
        <div class="k-field" class:k-field--error={whoError}>
          <label for="{id}-w">{m.grantWho()}</label>
          <span class="k-select-wrap">
            <select
              id="{id}-w"
              class="k-select"
              bind:this={whoSelect}
              bind:value={who}
              aria-invalid={whoError ? "true" : undefined}
              aria-describedby={whoError ? `${id}-w-e` : undefined}
            >
              <option value="">{m.addChoose()}</option>
              {#each members.data ?? [] as mb (mb.id)}<option value={mb.id}>{mb.name}</option>{/each}
            </select><Icon name="cd" small />
          </span>
          {#if whoError}<p class="k-field-msg" id="{id}-w-e">{whoError}</p>{/if}
        </div>
        <div class="k-field">
          <label for="{id}-v">{m.verb()}</label>
          <span class="k-select-wrap">
            <select id="{id}-v" class="k-select" bind:value={verb}>
              {#each VERBS as v (v)}<option value={v}>{v}</option>{/each}
            </select><Icon name="cd" small />
          </span>
        </div>
        {#if verb === "CREATE"}
          <div class="k-field" class:k-field--error={kindError}>
            <label for="{id}-k">{m.createKind()}</label>
            <input
              id="{id}-k"
              class="k-input mono"
              bind:this={kindInput}
              bind:value={createKind}
              autocomplete="off"
              spellcheck="false"
              aria-invalid={kindError ? "true" : undefined}
              aria-describedby={kindError ? `${id}-k-e ${id}-k-h` : `${id}-k-h`}
            />
            <p class="help" id="{id}-k-h">{m.createKindHelp()}</p>
            {#if kindError}<p class="k-field-msg" id="{id}-k-e">{kindError}</p>{/if}
          </div>
        {/if}
      </div>
      <div class="a-actions">
        <button class="k-btn k-btn--primary" disabled={give.isPending}>
          {give.isPending ? m.granting() : m.grant()}
        </button>
      </div>
    </form>
  {/if}
{/if}

{#if revoking}
  {@const r = revoking}
  {@const word = verbWord(r.verb, r.kind)}
  <Confirm
    bind:open={revokeOpen}
    title={m.revokeTitle({ verb: word, name: r.name })}
    action={m.revoke()}
    danger
    busy={revoke.isPending}
    onconfirm={() => revoke.mutate(r)}
  >
    <p>{m.revokeBody({ name: r.name, verb: word, object })}</p>
  </Confirm>
{/if}
