<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Grants of one object, of everyone or of one principal (and its teams): where each row comes from; a direct grant is
     removed here (asks first), an inherited or role row is not. Give access opens the dialog that gives a member one
     verb on the object. `manage` false hides give and remove (a person without MANAGE; the server refuses them
     anyway). A grant may have an end, given with it or changed on its row; never one of MANAGE. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import { sameSession } from "#lib/person.ts";
  import * as m from "#lib/i18n/gen/access.ts";
  import { keys } from "#lib/query.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import EndField from "./EndField.svelte";
  import { ended, endText } from "./ends.ts";
  import GrantDialog from "./GrantDialog.svelte";
  import { type Change, changeBody, directRow, type Ending, writeGrant } from "./grants.ts";
  import { membersQuery } from "./members.ts";
  import type { Grant, ObjectGrants } from "./model.ts";
  import { nameOf } from "./name.ts";
  import { grantsQuery, objectWord, parentRef, sourceWord, verbWord, warningText } from "./objects.ts";

  let { ws, object, manage = true }: { ws: string; object: string; manage?: boolean } = $props();
  const id = $props.id();
  const client = useQueryClient();
  const members = createQuery(() => membersQuery(ws));
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  let filter = $state("");
  const grants = createQuery(() => grantsQuery(ws, object, filter));
  const missing = $derived(grants.error instanceof ApiError && grants.error.status === 404);

  let done = $state("");
  let gone = $state("");
  const unsay = () => {
    done = "";
    gone = "";
  };
  const refresh = () => client.invalidateQueries({ queryKey: keys.grantAll(ws) });

  // One dialog for each opening: it starts empty, or with the grant that a warning asks for.
  let giving = $state.raw<{ object: string; grantee: string; verb: string } | undefined>();
  let giveOpen = $state(false);
  function askGive(what: string, grantee = "", verb = "READ") {
    unsay();
    giving = { object: what, grantee, verb };
    giveOpen = true;
  }

  let revoking = $state<Change | undefined>();
  let revokeOpen = $state(false);
  const revoke = createMutation(() => ({
    mutationFn: async (c: Change) => {
      await api.DELETE("/api/v1/w/{ws}/grants", { params: { path: { ws: c.ws } }, body: changeBody(c) });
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
    mutationFn: async ({ filter, ...c }: Ending & { filter: string }) => {
      const same = sameSession();
      const there = await client.fetchQuery({ ...grantsQuery(c.ws, c.object, filter), staleTime: 0 });
      await same();
      // Looked at last: the grant may end while the questions above are answered.
      const row = directRow(there, c);
      if (!row || ended(row.expires_at, Date.now())) return undefined;
      return writeGrant(c);
    },
    onMutate: unsay,
    onSuccess: (there: ObjectGrants | undefined, c: Ending & { filter: string }) => {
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
    if (end !== undefined) setEnd.mutate({ ...c, end, filter });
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

<div class="a-bar">
  <label class="k-filter" for="{id}-f">
    <span>{m.grantee()}</span>
    <select id="{id}-f" class="k-select" bind:value={filter}>
      <option value="">{m.granteeAny()}</option>
      {#each members.data ?? [] as mb (mb.id)}<option value={mb.id}>{mb.name}</option>{/each}
    </select>
  </label>
  {#if manage && grants.isSuccess}
    <button class="k-btn" onclick={() => askGive(object)}><Icon name="plus" />{m.give()}</button>
  {/if}
</div>

{#if done}
  <div class="k-callout k-callout--plain" role="status"><Icon name="check" />{done}</div>
{/if}
{#if gone}
  <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{gone}</div>
{/if}
{#if revoke.isError && revoke.variables}
  <ErrorState
    heading={2}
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
    heading={2}
    error={setEnd.error}
    title={m.endFailed({
      verb: verbWord(setEnd.variables.verb, setEnd.variables.kind),
      name: setEnd.variables.name,
      reason: reason(setEnd.error),
    })}
  />
{/if}

{#if grants.isPending}
  <Loading lines={3} />
{:else if missing}
  <div class="k-callout k-callout--warn" role="alert">
    <Icon name="warn" />{m.grantNotFound({ object: objectWord(object) })}
  </div>
{:else if grants.isError}
  <ErrorState heading={2} read error={grants.error} onRetry={() => grants.refetch()} />
{:else}
  {#if grants.data.owner}<p>{m.owner({ name: nameOf(grants.data.owner) })}</p>{/if}
  {#each grants.data.warnings as w (`${w.code} ${w.grantee.id}`)}
    {@const parent = w.code === "parent_not_visible" ? parentRef(object) : undefined}
    <div class="k-callout k-callout--warn">
      <Icon name="warn" />
      <div class="a-warn">
        {warningText(w, object)}
        {#if parent && manage && members.data?.some((mb) => mb.id === w.grantee.id)}
          <button class="k-btn k-btn--sm" onclick={() => askGive(parent, w.grantee.id, "USE")}>
            {m.giveThis({ verb: verbWord("USE"), object: objectWord(parent) })}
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
                <td data-label={g.source === "direct" ? m.colActions() : undefined}>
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
{/if}

{#if giving}
  {#key giving}<GrantDialog bind:open={giveOpen} {ws} {...giving} ongiven={(words) => (done = words)} />{/key}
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
