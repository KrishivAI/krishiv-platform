<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Check access (X8): may this principal do this verb on this object, with the chain of grants that allows it or the link
     that is missing; a denial offers the grant of the first missing link. `CREATE` is not asked: the API's question
     has no kind to create. Asking about someone else is recorded. -->
<script lang="ts">
  import { createMutation, createQuery } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/access.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { membersQuery } from "./members.ts";
  import { chainText, objectRef, objectWord, VERBS } from "./model.ts";

  let { ws, ongrant }: { ws: string; ongrant: (g: { object: string; grantee: string; verb: string }) => void } =
    $props();
  const id = $props.id();
  const members = createQuery(() => membersQuery(ws));

  let who = $state("");
  let verb = $state<string>("READ");
  let typed = $state("");
  let whoError = $state("");
  let objectError = $state("");
  let whoSelect: HTMLSelectElement | undefined = $state();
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
    const object = objectRef(typed);
    whoError = who === "" ? m.explainWhoRequired() : "";
    objectError = object === undefined ? m.objectRequired() : "";
    if (whoError) whoSelect?.focus();
    else if (object === undefined) objectInput?.focus();
    else {
      const name = members.data?.find((mb) => mb.id === who)?.name ?? who;
      ask.mutate({ principal: who, name, verb, object });
    }
  }
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));
</script>

<section class="k-panel" aria-labelledby="{id}-h">
  <div class="k-panel-head"><h2 id="{id}-h">{m.explainTitle()}</h2></div>
  <div class="k-panel-body stack">
    {#if members.isPending}
      <Loading lines={2} />
    {:else if members.isError}
      <ErrorState read error={members.error} onRetry={() => members.refetch()} />
    {:else}
      <form class="stack" onsubmit={submit} novalidate>
        <div class="a-form-row">
          <div class="k-field" class:k-field--error={whoError}>
            <label for="{id}-w">{m.explainWho()}</label>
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
                {#each members.data as mb (mb.id)}<option value={mb.id}>{mb.name}</option>{/each}
              </select><Icon name="cd" small />
            </span>
            {#if whoError}<p class="k-field-msg" id="{id}-w-e">{whoError}</p>{/if}
          </div>
          <div class="k-field">
            <label for="{id}-v">{m.explainDo()}</label>
            <span class="k-select-wrap">
              <select id="{id}-v" class="k-select" bind:value={verb}>
                {#each VERBS.filter((x) => x !== "CREATE") as v (v)}<option value={v}>{v}</option>{/each}
              </select><Icon name="cd" small />
            </span>
          </div>
          <div class="k-field" class:k-field--error={objectError}>
            <label for="{id}-o">{m.explainOn()}</label>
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
        </div>
        <div class="a-actions">
          <button class="k-btn k-btn--primary" disabled={ask.isPending}>
            {ask.isPending ? m.explaining() : m.explain()}
          </button>
        </div>
      </form>
    {/if}
    {#if ask.isError}
      <ErrorState error={ask.error} title={m.explainFailed({ reason: reason(ask.error) })} />
    {:else if ask.isSuccess && ask.variables}
      {@const asked = ask.variables}
      {@const answer = ask.data}
      <!-- The first link that is missing is what to grant: without `USE` above, a grant on the object gives nothing. -->
      {@const missing = answer.chain.find((link) => link.held_by === "missing")}
      <div class="k-callout {answer.allowed ? 'k-callout--plain' : 'k-callout--warn'}" role="status">
        <Icon name={answer.allowed ? "check" : "lock"} />
        <div>
          <strong>
            {#if answer.allowed}
              {m.explainYes({ name: asked.name, verb: asked.verb, object: objectWord(asked.object) })}
            {:else if answer.state}
              {m.explainState({ name: asked.name, state: answer.state })}
            {:else if missing}
              {m.explainLacks({ name: asked.name, verb: missing.verb, object: objectWord(missing.object) })}
            {:else}
              {m.explainNo({ name: asked.name, verb: asked.verb, object: objectWord(asked.object) })}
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
      </div>
      {#if !answer.allowed && !answer.state}
        {@const { verb: toGrant, object: on } = missing ?? asked}
        <div class="a-actions">
          <button
            class="k-btn k-btn--sm"
            onclick={() => ongrant({ object: on, grantee: asked.principal, verb: toGrant })}
          >
            <Icon name="plus" />{m.grantThis({ verb: toGrant, object: objectWord(on) })}
          </button>
        </div>
      {/if}
    {/if}
    <p class="muted">{m.explainNote()}</p>
  </div>
</section>
