<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- An agent's credentials: two at most, each with a secret that is shown once. Mount it anew for each agent. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import {
    type Agent,
    type AgentCredential,
    agentCredentialsQuery,
    CREDENTIALS_MAX,
    type NewCredential,
    refusalText,
  } from "#lib/agents/model.ts";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { SECRET } from "#lib/api/secret.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/agents.ts";
  import * as tk from "#lib/i18n/gen/tokens.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { keys } from "#lib/query.ts";
  import { meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { defaultLifetime, expiry, lifetimeChoices } from "#lib/tokens/model.ts";
  import "#lib/tokens/tokens.css";
  import Icon from "#lib/ui/Icon.svelte";

  let { agent }: { agent: Agent } = $props();

  const id = $props.id();
  const client = useQueryClient();
  const me = createQuery(meQuery);
  const list = createQuery(() => agentCredentialsQuery(agent.id));
  const items = $derived(list.data ?? []);
  const full = $derived(items.length >= CREDENTIALS_MAX);

  const max = $derived(me.data?.max_token_lifetime_days ?? 365);
  const choices = $derived(lifetimeChoices(max));
  const lifetimeLabel = (d: number | null) => (d === null ? tk.orgLongest() : tk.days({ count: d }));
  const date = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
  const dateTime = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }),
  );

  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(timer);
  });

  const refresh = () => client.invalidateQueries({ queryKey: keys.agentCredentials(agent.id) });

  let formOpen = $state(false);
  let days = $state<number | null>(null);
  let lifetime: HTMLSelectElement | undefined = $state();
  let made = $state<NewCredential | undefined>();
  let copied = $state<"id" | "secret" | "">("");

  const create = createMutation(() => ({
    ...SECRET,
    mutationFn: async (life: number | null) =>
      body(
        await api.POST("/api/v1/org/agents/{agent}/credentials", {
          params: { path: { agent: agent.id } },
          body: life === null ? {} : { expires_at: new Date(Date.now() + life * 86_400_000).toISOString() },
        }),
      ),
    onSuccess(answer: NewCredential) {
      made = answer;
      copied = "";
      formOpen = false;
      create.reset();
    },
    onError(error: unknown) {
      // The organization's longest life may have been lowered since it was read.
      if (error instanceof ApiError && error.status === 400)
        void client.invalidateQueries({ queryKey: keys.me(), exact: true });
    },
    onSettled: refresh,
  }));

  $effect(() => {
    if (formOpen && !choices.includes(days)) days = defaultLifetime(max);
  });

  async function openForm() {
    made = undefined;
    deleted = "";
    create.reset();
    days = defaultLifetime(max);
    formOpen = true;
    await tick();
    lifetime?.focus();
  }

  async function copy(what: "id" | "secret", text: string) {
    try {
      await navigator.clipboard.writeText(text);
      copied = what;
    } catch {
      copied = ""; // The text stays in its field, to select by hand.
    }
  }

  let deleting = $state<AgentCredential | undefined>();
  let deleteOpen = $state(false);
  let deleted = $state("");
  const remove = createMutation(() => ({
    mutationFn: async (one: AgentCredential) => {
      await api.DELETE("/api/v1/org/agents/{agent}/credentials/{credential}", {
        params: { path: { agent: agent.id, credential: one.id } },
      });
    },
    onMutate: () => {
      deleted = "";
    },
    onSuccess(_: void, one: AgentCredential) {
      deleted = one.client_id;
      if (made?.id === one.id) made = undefined;
    },
    onSettled: () => {
      deleteOpen = false;
      return refresh();
    },
  }));
</script>

<div class="t-head">
  <h2 id="{id}-t">{m.credentials()}</h2>
  {#if !formOpen && !full}
    <button class="k-btn k-btn--sm" disabled={!list.data || !me.data} onclick={openForm}>
      <Icon name="plus" />{m.newCredential()}
    </button>
  {/if}
</div>
<div class="stack">
  <p class="sub">{m.credentialsIntro()}</p>
  {#if full}<p class="sub">{m.credentialLimit({ count: items.length })}</p>{/if}

  {#if made}
    {@const one = made}
    <div class="k-callout k-callout--ok t-secret" role="status">
      <Icon name="check" />
      <div class="stack">
        <p>{m.credentialMade()}</p>
        <div class="t-secret-row">
          <input
            class="k-input mono"
            readonly
            value={one.client_id}
            aria-label={m.clientId()}
            onfocus={(e) => e.currentTarget.select()}
          />
          <button class="k-btn" onclick={() => copy("id", one.client_id)}>
            <Icon name={copied === "id" ? "check" : "copy"} />{copied === "id" ? m.copied() : m.copyId()}
          </button>
        </div>
        <div class="t-secret-row">
          <input
            class="k-input mono"
            readonly
            value={one.client_secret}
            aria-label={m.clientSecret()}
            onfocus={(e) => e.currentTarget.select()}
          />
          <button class="k-btn" onclick={() => copy("secret", one.client_secret)}>
            <Icon name={copied === "secret" ? "check" : "copy"} />{copied === "secret" ? m.copied() : m.copySecret()}
          </button>
        </div>
        <div><button class="k-btn" onclick={() => (made = undefined)}>{m.done()}</button></div>
      </div>
    </div>
  {/if}
  {#if deleted}
    <div class="k-callout k-callout--plain" role="status">
      <Icon name="check" />{m.credentialDeleted({ id: deleted })}
    </div>
  {/if}
  {#if remove.isError}
    <ErrorState error={remove.error} title={m.credentialDeleteFailed({ reason: refusalText(remove.error) })} />
  {/if}

  {#if formOpen}
    <form
      class="k-card t-form stack"
      aria-labelledby="{id}-f"
      novalidate
      onsubmit={(e) => {
        e.preventDefault();
        create.mutate(days);
      }}
    >
      <h3 id="{id}-f">{m.newCredential()}</h3>
      {#if create.isError}
        <ErrorState error={create.error} title={m.credentialFailed({ reason: refusalText(create.error) })} />
      {/if}
      <div class="k-field">
        <label for="{id}-d">{m.credentialLifetime()}</label>
        <div class="k-select-wrap">
          <select id="{id}-d" class="k-select" bind:this={lifetime} bind:value={days} aria-describedby="{id}-dh">
            {#each choices as d (d)}<option value={d}>{lifetimeLabel(d)}</option>{/each}
          </select>
          <Icon name="cd" small />
        </div>
        <p class="help" id="{id}-dh">{m.credentialMax({ count: max })}</p>
      </div>
      <div class="t-form-actions">
        <button class="k-btn k-btn--primary" disabled={create.isPending}>
          {create.isPending ? m.creating() : m.credentialCreate()}
        </button>
        <button type="button" class="k-btn" disabled={create.isPending} onclick={() => (formOpen = false)}>
          {m.cancel()}
        </button>
      </div>
    </form>
  {/if}

  {#if list.isPending}
    <Loading lines={2} />
  {:else if list.isError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {/if}
  {#if list.data && items.length === 0}
    <Empty title={m.noCredentials()} body={m.noCredentialsBody()} icon="key" />
  {:else if items.length}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.credentialsLabel({ name: agent.name })}>
      <table class="k-grid k-grid--cards">
        <thead>
          <tr>
            <th>{m.colClient()}</th>
            <th>{m.colMade()}</th>
            <th>{m.colLastUsed()}</th>
            <th>{m.colExpires()}</th>
            <th><span class="sr-only">{m.colActions()}</span></th>
          </tr>
        </thead>
        <tbody>
          {#each items as c (c.id)}
            {@const ends = expiry(c.expires_at, now, date)}
            <tr>
              <td class="lead mono c-id" data-label={m.colClient()}>{c.client_id}</td>
              <td data-label={m.colMade()}>{date.format(Date.parse(c.created_at))}</td>
              <td class="t-wrap" data-label={m.colLastUsed()}>
                {c.last_used_at ? dateTime.format(Date.parse(c.last_used_at)) : m.neverUsed()}
              </td>
              <td data-label={m.colExpires()}>
                {#if ends.tone === "plain"}{ends.text}{:else}
                  <span class="k-badge {ends.tone === 'soon' ? 'k-badge--warn' : 'k-badge--err'}">{ends.text}</span>
                {/if}
              </td>
              <td>
                <button
                  class="k-btn k-btn--sm"
                  aria-label={m.credentialDeleteName({ id: c.client_id })}
                  disabled={remove.isPending}
                  onclick={() => {
                    deleting = c;
                    remove.reset();
                    deleteOpen = true;
                  }}
                >
                  {m.credentialDelete()}
                </button>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
</div>

<Confirm
  bind:open={deleteOpen}
  title={m.credentialDeleteTitle()}
  action={m.credentialDelete()}
  danger
  busy={remove.isPending}
  onconfirm={() => deleting && remove.mutate(deleting)}
>
  <p>{m.credentialDeleteBody({ id: deleting?.client_id ?? "" })}</p>
</Confirm>

<style>
  /* Between the cards (under 768 px) and 1024 px the table must fit beside the menu: the id wraps. */
  @media (min-width: 768px) and (max-width: 1023px) {
    .c-id {
      white-space: normal;
      overflow-wrap: anywhere;
      min-width: 10rem;
    }
  }
</style>
