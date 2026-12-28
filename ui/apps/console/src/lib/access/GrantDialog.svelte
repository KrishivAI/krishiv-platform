<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Give access: one verb on one object to a member, with an end or none. The opener names the object and may fill in
     who and what, or names the `person`, and then the object is asked for when it has none; it closes on success and tells `ongiven` in words. A refusal is shown inside. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/access.ts";
  import { keys } from "#lib/query.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import EndField from "./EndField.svelte";
  import { endText } from "./ends.ts";
  import { directRow, type Ending, writeGrant } from "./grants.ts";
  import { membersQuery } from "./members.ts";
  import { type ObjectGrants, VERBS } from "./model.ts";
  import { objectRef, objectWord, verbWord } from "./objects.ts";

  let {
    open = $bindable(false),
    ws,
    object,
    grantee = "",
    person,
    verb: asked = "READ",
    ongiven,
  }: {
    open?: boolean;
    ws: string;
    object: string;
    grantee?: string;
    person?: { id: string; name: string };
    verb?: string;
    ongiven: (words: string) => void;
  } = $props();
  const client = useQueryClient();
  const members = createQuery(() => membersQuery(ws));

  let who = $state(untrack(() => person?.id ?? grantee));
  let verb = $state(untrack(() => asked));
  let kind = $state("");
  let typed = $state("");
  let whoError = $state("");
  let onError = $state("");
  let kindError = $state("");
  let whoSelect: HTMLSelectElement | undefined = $state();
  let onInput: HTMLInputElement | undefined = $state();
  let kindInput: HTMLInputElement | undefined = $state();
  let end: EndField | undefined = $state();

  const give = createMutation(() => ({
    mutationFn: writeGrant,
    onSuccess: (there: ObjectGrants, c: Ending) => {
      // The end the row has now, as the server answers it: a grant that was there keeps its own when none was given.
      const row = directRow(there, c);
      const until = row ? row.expires_at : c.end;
      const what = { verb: verbWord(c.verb, c.kind), name: c.name };
      open = false;
      ongiven(until ? m.grantedUntil({ ...what, when: endText(until) }) : m.granted(what));
    },
    onSettled: () => client.invalidateQueries({ queryKey: keys.grantAll(ws) }),
  }));
  function submit() {
    const creates = verb === "CREATE" ? kind.trim() : "";
    whoError = who === "" ? m.grantWhoRequired() : "";
    kindError = verb === "CREATE" && creates === "" ? m.createKindRequired() : "";
    const on = object === "" ? objectRef(typed) : object;
    onError = on === undefined ? m.objectRequired() : "";
    if (whoError) return whoSelect?.focus();
    if (kindError) return kindInput?.focus();
    if (on === undefined) return onInput?.focus();
    // MANAGE has no end field: nothing is read and none is sent.
    const at = end ? end.read() : null;
    if (at === undefined) return;
    give.mutate({
      ws,
      object: on,
      grantee: who,
      name: person?.name ?? members.data?.find((mb) => mb.id === who)?.name ?? who,
      verb,
      kind: creates,
      ...(at === null ? {} : { end: at }),
    });
  }
</script>

<FormDialog
  bind:open
  title={person ? m.giveTo({ name: person.name }) : m.giveTitle({ object: objectWord(object) })}
  action={give.isPending ? m.giving() : m.give()}
  busy={give.isPending || !members.isSuccess}
  onsubmit={submit}
>
  {#if members.isPending}
    <Loading lines={2} />
  {:else if members.isError}
    <ErrorState read error={members.error} onRetry={() => members.refetch()} />
  {:else}
    {#if !person}
      <Field label={m.grantWho()} error={whoError}>
        {#snippet control(at)}
          <span class="k-select-wrap">
            <select class="k-select" {...at} bind:this={whoSelect} bind:value={who}>
              <option value="">{m.addChoose()}</option>
              {#each members.data as mb (mb.id)}<option value={mb.id}>{mb.name}</option>{/each}
            </select><Icon name="cd" small />
          </span>
        {/snippet}
      </Field>
    {/if}
    <Field label={m.verb()}>
      {#snippet control(at)}
        <span class="k-select-wrap">
          <select class="k-select" {...at} bind:value={verb}>
            {#each VERBS as v (v)}<option value={v}>{verbWord(v)}</option>{/each}
          </select><Icon name="cd" small />
        </span>
      {/snippet}
    </Field>
    {#if verb === "CREATE"}
      <Field label={m.createKind()} hint={m.createKindHelp()} error={kindError}>
        {#snippet control(at)}
          <input
            class="k-input mono"
            {...at}
            bind:this={kindInput}
            bind:value={kind}
            autocomplete="off"
            spellcheck="false"
          />
        {/snippet}
      </Field>
    {/if}
    {#if object === ""}
      <Field label={m.explainOn()} hint={m.objectHelp()} error={onError}>
        {#snippet control(at)}
          <input
            class="k-input mono"
            {...at}
            bind:this={onInput}
            bind:value={typed}
            autocomplete="off"
            spellcheck="false"
          />
        {/snippet}
      </Field>
    {:else if person}
      <p class="muted">{m.explainOn()} <span class="mono">{objectWord(object)}</span></p>
    {/if}
    {#if verb !== "MANAGE"}<EndField bind:this={end} help={m.endHelpGrant} />{/if}
  {/if}
  {#if give.isError && give.variables}
    <ErrorState
      error={give.error}
      title={m.grantFailed({
        verb: verbWord(give.variables.verb, give.variables.kind),
        name: give.variables.name,
        reason: give.error instanceof ApiError ? give.error.message : String(give.error),
      })}
    />
  {/if}
</FormDialog>
