<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Who can reach what (X8): may this principal do this verb on this object, with the chain of grants that allows it or
     the link that is missing; a denial offers to give the first missing link. Below the answer, the object's grants;
     asked about anyone, only those. `CREATE` is not asked: the API's question has no kind to create. Asking about
     someone else is recorded. On a member's own page `person` is who is asked about: there is no field for it, and a
     link that names the object opens with the answer. -->
<script lang="ts">
  import { createMutation, createQuery } from "@tanstack/svelte-query";
  import { onMount, untrack } from "svelte";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/access.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import GrantDialog from "./GrantDialog.svelte";
  import GrantsTab from "./GrantsTab.svelte";
  import { membersQuery } from "./members.ts";
  import { VERBS } from "./model.ts";
  import { chainText, objectRef, objectWord, verbWord } from "./objects.ts";

  let {
    ws,
    object,
    verb: asks = "READ",
    person,
    onobject,
  }: {
    ws: string;
    object: string;
    verb?: string;
    person?: { id: string; name: string };
    onobject: (object: string, verb: string) => void;
  } = $props();
  const id = $props.id();
  const members = createQuery(() => membersQuery(ws));

  let who = $state(untrack(() => person?.id ?? ""));
  let verb = $state<string>(untrack(() => asks));
  // Another object in the address (a link, Back) replaces what was typed.
  let typed = $derived(object);
  let objectError = $state("");
  let objectInput: HTMLInputElement | undefined = $state();

  type Asked = { principal: string; name: string; verb: string; object: string };
  const ask = createMutation(() => ({
    mutationFn: async ({ principal, verb, object }: Asked) =>
      body(
        await api.POST("/api/v1/w/{ws}/access:explain", {
          params: { path: { ws } },
          body: { principal, verb, object },
        }),
      ),
  }));
  function submit(e: SubmitEvent) {
    e.preventDefault();
    const ref = objectRef(typed);
    objectError = ref === undefined ? m.objectRequired() : "";
    if (ref === undefined) return objectInput?.focus();
    done = "";
    onobject(ref, verb);
    if (who === "") return ask.reset();
    ask.mutate({ principal: who, name: nameOf(who), verb, object: ref });
  }
  const nameOf = (id: string) => person?.name ?? members.data?.find((mb) => mb.id === id)?.name ?? id;
  onMount(() => {
    const ref = objectRef(object);
    if (person && ref !== undefined) ask.mutate({ principal: person.id, name: person.name, verb, object: ref });
  });
  // An answer is for the object of the address: after a link or Back to another one, the earlier answer is not shown.
  const current = $derived(ask.variables !== undefined && ask.variables.object === objectRef(object));
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  // What a denial offers to give, one dialog for each opening. Once given, the same question is asked again.
  let giving = $state.raw<{ object: string; grantee: string; verb: string } | undefined>();
  let giveOpen = $state(false);
  let done = $state("");
  function given(words: string) {
    done = words;
    if (ask.variables) ask.mutate(ask.variables);
  }
</script>

<section class="stack" aria-labelledby="{id}-h">
  <h2 class="sr-only" id="{id}-h">{person ? m.personReachTitle({ name: person.name }) : m.reachTitle()}</h2>
  {#if members.isPending}
    <Loading lines={2} />
  {:else if members.isError}
    <ErrorState heading={2} read error={members.error} onRetry={() => members.refetch()} />
  {:else}
    <div class="a-ask">
      <form class="stack" onsubmit={submit} novalidate>
        <div class="a-form-row">
          {#if !person}
            <Field label={m.explainWho()}>
              {#snippet control(at)}
                <span class="k-select-wrap">
                  <select class="k-select" {...at} bind:value={who}>
                    <option value="">{m.whoAnyone()}</option>
                    {#each members.data as mb (mb.id)}<option value={mb.id}>{mb.name}</option>{/each}
                  </select><Icon name="cd" small />
                </span>
              {/snippet}
            </Field>
          {/if}
          <Field label={m.explainDo()} short>
            {#snippet control(at)}
              <span class="k-select-wrap">
                <select class="k-select" {...at} bind:value={verb} disabled={who === ""}>
                  {#each VERBS.filter((x) => x !== "CREATE") as v (v)}<option value={v}>{verbWord(v)}</option>{/each}
                </select><Icon name="cd" small />
              </span>
            {/snippet}
          </Field>
          <Field label={m.explainOn()} hint={m.objectHelp()} error={objectError}>
            {#snippet control(at)}
              <input
                class="k-input mono"
                {...at}
                bind:this={objectInput}
                bind:value={typed}
                autocomplete="off"
                spellcheck="false"
              />
            {/snippet}
          </Field>
        </div>
        <div class="a-actions">
          <button class={["k-btn", !person && "k-btn--primary"]} disabled={ask.isPending}>
            {ask.isPending ? m.checking() : m.check()}
          </button>
          <p class="muted">{m.explainNote()}</p>
        </div>
      </form>
      <div class="stack">
        {#if done && current}
          <div class="k-callout k-callout--plain" role="status"><Icon name="check" />{done}</div>
        {/if}
        {#if ask.isError && current}
          <ErrorState error={ask.error} title={m.explainFailed({ reason: reason(ask.error) })} />
        {:else if ask.isSuccess && ask.variables && current}
          {@const asked = ask.variables}
          {@const answer = ask.data}
          {@const what = { name: asked.name, verb: verbWord(asked.verb), object: objectWord(asked.object) }}
          <!-- The first link that is missing is what to give: without `USE` above, a grant on the object gives nothing. -->
          {@const missing = answer.chain.find((link) => link.held_by === "missing")}
          <div class="k-callout {answer.allowed ? 'k-callout--plain' : 'k-callout--warn'}" role="status">
            <Icon name={answer.allowed ? "check" : "lock"} />
            <div>
              <strong>
                {#if answer.allowed}
                  {m.explainYes(what)}
                {:else if answer.state}
                  {m.explainState({ name: asked.name, state: answer.state })}
                {:else if missing}
                  {m.explainLacks({
                    ...what,
                    missing: m.link({ verb: verbWord(missing.verb), object: objectWord(missing.object) }),
                  })}
                {:else}
                  {m.explainNo(what)}
                {/if}
              </strong>
              {#if answer.chain.length > 0}
                <ol class="a-chain" aria-label={m.chainLabel()}>
                  {#each answer.chain as link, i (i)}
                    <li><Icon name={link.held_by === "missing" ? "x" : "check"} />{chainText(link)}</li>
                  {/each}
                </ol>
              {/if}
            </div>
            {#if !answer.allowed && !answer.state}
              {@const { verb: toGive, object: on } = missing ?? asked}
              <div class="acts">
                <button
                  class="k-btn"
                  onclick={() => {
                    giving = { object: on, grantee: asked.principal, verb: toGive };
                    giveOpen = true;
                  }}
                >
                  <Icon name="plus" />{m.giveThis({ verb: verbWord(toGive), object: objectWord(on) })}
                </button>
              </div>
            {/if}
          </div>
        {/if}
      </div>
    </div>
  {/if}
</section>

{#if object !== ""}
  <section class="stack a-grants" aria-labelledby="{id}-g">
    <h2 id="{id}-g">{m.grantsLabel({ object: objectWord(object) })}</h2>
    {#key `${ws} ${object}`}<GrantsTab {ws} {object} />{/key}
  </section>
{/if}

{#if giving}
  {#key giving}<GrantDialog bind:open={giveOpen} {ws} {...giving} ongiven={given} />{/key}
{/if}
