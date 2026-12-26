<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Grants of one object, of everyone or of one principal (and its teams): where each row comes from; a direct grant is
     removed here (asks first), an inherited or role row is not. Grant gives a member one verb on the object. `fixed`:
     the page names the object (a catalog page), so there is no object field; `manage` false hides grant and revoke
     (a person without MANAGE; the server refuses them anyway). A grant may have an end, given with it or changed on
     its row; never one of MANAGE. -->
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
  import EndField from "./EndField.svelte";
  import { ended, endText } from "./ends.ts";
  import { membersQuery } from "./members.ts";
  import {
    type Grant,
    type ObjectGrants,
    grantsQuery,
    objectRef,
    objectWord,
    parentRef,
    sourceWord,
    VERBS,
    verbWord,
    warningText,
  } from "./model.ts";
  import { nameOf } from "./name.ts";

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

  // What is typed, until another object is shown.
  let typed = $derived(object);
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

  /** The missing grant on what the object is in, ready in the form below: it is given with Grant, not here. */
  function toParent(grantee: string, parent: string) {
    who = grantee;
    verb = "USE";
    typed = parent;
    objectError = "";
    unsay();
    onobject?.(parent);
    objectInput?.focus();
  }

  let done = $state("");
  let gone = $state("");
  const unsay = () => {
    done = "";
    gone = "";
  };
  const refresh = () => client.invalidateQueries({ queryKey: keys.grantAll(ws) });

  let who = $state(untrack(() => prefill?.grantee ?? ""));
  let verb = $state<string>(untrack(() => prefill?.verb ?? "READ"));
  let createKind = $state("");
  let whoError = $state("");
  let kindError = $state("");
  let whoSelect: HTMLSelectElement | undefined = $state();
  let kindInput: HTMLInputElement | undefined = $state();
  let grantEnd: EndField | undefined = $state();
  /** A change, with the object it was asked on: a write that waits keeps it, whatever the page shows by then. */
  type Change = {
    ws: string;
    object: string;
    filter: string;
    grantee: string;
    name: string;
    verb: string;
    kind: string;
  };
  /** An end to set with a change; `null` takes it away, none leaves the row's as it is. */
  type Ending = Change & { end?: string | null };
  const change = ({ object, grantee, verb, kind }: Change) => ({
    object,
    grantee,
    verbs: [verb],
    ...(verb === "CREATE" ? { kind } : {}),
  });
  const add = async ({ end, ...c }: Ending) =>
    body(
      await api.POST("/api/v1/w/{ws}/grants", {
        params: { path: { ws: c.ws } },
        body: { ...change(c), ...(end === undefined ? {} : { expires_at: end }) },
      }),
    );
  const directRow = (there: ObjectGrants | undefined, c: Change) =>
    there?.items.find(
      (g) => g.source === "direct" && g.grantee.id === c.grantee && g.verb === c.verb && g.kind === c.kind,
    );
  const give = createMutation(() => ({
    mutationFn: add,
    onMutate: unsay,
    onSuccess: (there: ObjectGrants, c: Ending) => {
      // The end the row has now, as the server answers it: a grant that was there keeps its own when none was given.
      const row = directRow(there, c);
      const until = row ? row.expires_at : c.end;
      const what = { verb: verbWord(c.verb, c.kind), name: c.name };
      done = until ? m.grantedUntil({ ...what, when: endText(until) }) : m.granted(what);
      createKind = "";
      grantEnd?.clear();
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
    else {
      // MANAGE has no end field: nothing is read and none is sent.
      const end = grantEnd ? grantEnd.read() : null;
      if (end === undefined) return;
      give.mutate({
        ws,
        object,
        filter,
        grantee: who,
        name: members.data?.find((mb) => mb.id === who)?.name ?? who,
        verb,
        kind,
        ...(end === null ? {} : { end }),
      });
    }
  }

  let revoking = $state<Change | undefined>();
  let revokeOpen = $state(false);
  const revoke = createMutation(() => ({
    mutationFn: async (c: Change) => {
      await api.DELETE("/api/v1/w/{ws}/grants", { params: { path: { ws: c.ws } }, body: change(c) });
    },
    onMutate: unsay,
    onSuccess: (_: void, c: Change) => {
      done = m.revoked({ verb: verbWord(c.verb, c.kind), name: c.name });
    },
    onSettled: () => {
      revokeOpen = false;
      return refresh();
    },
  }));
  const changeOf = (g: Grant): Change => ({
    ws,
    object,
    filter,
    grantee: g.grantee.id,
    name: nameOf(g.grantee),
    verb: g.verb,
    kind: g.kind,
  });
  function askRevoke(g: Grant) {
    revoking = changeOf(g);
    revokeOpen = true;
  }

  let ending = $state<{ change: Change; end: string | undefined } | undefined>();
  let endOpen = $state(false);
  let rowEnd: EndField | undefined = $state();
  const setEnd = createMutation(() => ({
    // The write makes a grant that is not there, so the list is read again first: a row that someone removed, or that
    // ended while the dialog was open, is not given back. A removal or end between that read and the write can still
    // be undone: closing it needs a conditional write in the API (a known limit). `undefined`: nothing was written.
    mutationFn: async (c: Ending) => {
      const there = await client.fetchQuery({ ...grantsQuery(c.ws, c.object, c.filter), staleTime: 0 });
      const row = directRow(there, c);
      return row && !ended(row.expires_at, Date.now()) ? add(c) : undefined;
    },
    onMutate: unsay,
    onSuccess: (there: ObjectGrants | undefined, c: Ending) => {
      const what = { verb: verbWord(c.verb, c.kind), name: c.name };
      if (!there) gone = m.endGone(what);
      else done = c.end ? m.endSet({ ...what, when: endText(c.end) }) : m.endRemoved(what);
    },
    onSettled: () => {
      endOpen = false;
      return refresh();
    },
  }));
  function askEnd(g: Grant) {
    ending = { change: changeOf(g), end: g.expires_at };
    endOpen = true;
  }
  function submitEnd(c: Change) {
    const end = rowEnd?.read();
    if (end !== undefined) setEnd.mutate({ ...c, end });
  }

  // A minute tick: a grant that ends while the page is open says so, and the rows are read again; the server decides
  // what is still there.
  let now = $state(Date.now());
  $effect(() => {
    const tick = setInterval(() => {
      now = Date.now();
      if (grants.data?.items.some((g) => ended(g.expires_at, now))) void grants.refetch();
    }, 60_000);
    return () => clearInterval(tick);
  });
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
{#if gone}
  <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{gone}</div>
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
{#if setEnd.isError && setEnd.variables}
  <ErrorState
    error={setEnd.error}
    title={m.endFailed({
      verb: verbWord(setEnd.variables.verb, setEnd.variables.kind),
      name: setEnd.variables.name,
      reason: reason(setEnd.error),
    })}
  />
{/if}

{#if object === ""}
  <Empty title={m.grantsEmptyTitle()} body={m.grantsEmptyBody()} icon="shield" />
{:else if grants.isPending}
  <Loading lines={3} />
{:else if missing}
  <div class="k-callout k-callout--warn" role="alert">
    <Icon name="warn" />{m.grantNotFound({ object: objectWord(object) })}
  </div>
{:else if grants.isError}
  <ErrorState read error={grants.error} onRetry={() => grants.refetch()} />
{:else}
  {#if grants.data.owner}<p>{m.owner({ name: nameOf(grants.data.owner) })}</p>{/if}
  {#each grants.data.warnings as w (`${w.code} ${w.grantee.id}`)}
    {@const parent = w.code === "parent_not_visible" ? parentRef(object) : undefined}
    <div class="k-callout k-callout--warn">
      <Icon name="warn" />
      <div class="a-warn">
        {warningText(w, object)}
        {#if parent && manage && !fixed && members.data?.some((mb) => mb.id === w.grantee.id)}
          <button class="k-btn k-btn--sm" onclick={() => toParent(w.grantee.id, parent)}>
            {m.warnParentGrant({ parent: objectWord(parent) })}
          </button>
        {/if}
      </div>
    </div>
  {/each}
  {#if grants.data.items.length === 0}
    <p class="muted">{m.noGrants()}</p>
  {:else}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.grantsLabel({ object: objectWord(object) })}>
      <table class="k-grid k-grid--cards">
        <thead>
          <tr>
            <th>{m.colGrantee()}</th>
            <th>{m.colVerb()}</th>
            <th>{m.colSource()}</th>
            <th>{m.colEnds()}</th>
            {#if manage}<th><span class="sr-only">{m.colActions()}</span></th>{/if}
          </tr>
        </thead>
        <tbody>
          {#each grants.data.items as g (sourceKey(g))}
            {@const word = verbWord(g.verb, g.kind)}
            {@const over = ended(g.expires_at, now)}
            <tr>
              <td class="lead" data-label={m.colGrantee()}>{nameOf(g.grantee)}</td>
              <td data-label={m.colVerb()}>{word}</td>
              <td data-label={m.colSource()}>{sourceWord(g.source)}</td>
              <td data-label={m.colEnds()}>
                <div class="a-ends">
                  {#if g.expires_at}
                    <time datetime={g.expires_at}>
                      {over ? m.endPassed({ when: endText(g.expires_at) }) : endText(g.expires_at)}
                    </time>
                  {:else}
                    {m.endNone()}
                  {/if}
                  {#if manage && g.source === "direct" && g.verb !== "MANAGE" && !over}
                    <button
                      class="k-btn k-btn--sm"
                      aria-label={m.endChangeName({ verb: word, name: nameOf(g.grantee) })}
                      disabled={setEnd.isPending}
                      onclick={() => askEnd(g)}
                    >
                      {m.endChange()}
                    </button>
                  {/if}
                </div>
              </td>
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
      <h2 id="{id}-g">{m.grantTitle({ object: objectWord(object) })}</h2>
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
        {#if verb !== "MANAGE"}<EndField bind:this={grantEnd} help={m.endHelpGrant} />{/if}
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
    <p>{m.revokeBody({ name: r.name, verb: word, object: objectWord(object) })}</p>
  </Confirm>
{/if}

{#if ending}
  {@const { change: c, end } = ending}
  {@const word = verbWord(c.verb, c.kind)}
  <Confirm
    bind:open={endOpen}
    title={m.endChangeTitle({ verb: word, name: c.name })}
    action={m.endSave()}
    busy={setEnd.isPending}
    onconfirm={() => submitEnd(c)}
  >
    <p>{m.endChangeBody({ name: c.name, verb: word, object: objectWord(object) })}</p>
    {#key ending}<EndField bind:this={rowEnd} initial={end} help={m.endHelp} />{/key}
  </Confirm>
{/if}
