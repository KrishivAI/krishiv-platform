<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A new webhook, or the name, address and events of one. A new one's answer holds the signing secret: it goes to
     the page, which shows it once, so the form cannot close while the call is on its way. A change is saved against
     the version it was opened at; when someone else changed the webhook, the form offers to load theirs. -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { onMount } from "svelte";
  import { SECRET } from "#lib/api/secret.ts";
  import * as m from "#lib/i18n/gen/webhooks.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import {
    bodyOf,
    type CreatedWebhook,
    draftOf,
    type Field,
    GROUPS,
    problems,
    refusal,
    type Webhook,
  } from "./model.ts";
  import { changeWebhook, createWebhook, webhooksKey } from "./queries.ts";

  let {
    ws,
    webhook,
    current,
    onclose,
    oncreated,
    onsaved,
  }: {
    ws: string;
    /** The one to change; none for a new one. */
    webhook?: Webhook;
    /** The webhook as the server has it now; undefined when it is gone. Throws when it cannot be read. */
    current?: () => Promise<Webhook | undefined>;
    onclose: () => void;
    oncreated: (created: CreatedWebhook) => void;
    onsaved: (said: string) => void;
  } = $props();

  const client = useQueryClient();
  const id = $props.id();
  // svelte-ignore state_referenced_locally
  let base = $state.raw(webhook);
  // svelte-ignore state_referenced_locally
  let d = $state(draftOf(webhook));
  let wrong = $state<Partial<Record<Field, string>>>({});
  let refused = $state.raw<{ text: string; stale: boolean } | undefined>();
  /** The last "Load the current version" could not read it: the draft is kept. */
  let unread = $state(false);
  let form: HTMLFormElement | undefined = $state();
  const focusFirst = () => form?.querySelector<HTMLElement>("input")?.focus();
  onMount(focusFirst);

  const failed = (error: unknown) => {
    refused = refusal(error, !base, base?.name ?? d.name.trim());
    // It may have been saved all the same: the list below shows it.
    void client.invalidateQueries({ queryKey: webhooksKey(ws) });
  };
  const create = createMutation(() => ({
    ...SECRET,
    mutationFn: () => createWebhook(ws, bodyOf(d)),
    onSuccess: (created: CreatedWebhook) => {
      create.reset();
      oncreated(created);
    },
    onError: (error: unknown) => {
      create.reset();
      failed(error);
    },
  }));
  const change = createMutation(() => ({
    mutationFn: (to: Webhook) => changeWebhook(ws, to, bodyOf(d)),
    onSuccess: (saved: Webhook) => onsaved(m.saved({ name: saved.name })),
    onError: failed,
  }));
  const busy = $derived(create.isPending || change.isPending);

  function submit(e: SubmitEvent) {
    e.preventDefault();
    if (busy) return;
    refused = undefined;
    unread = false;
    wrong = problems(d);
    if (Object.keys(wrong).length > 0) {
      queueMicrotask(() => form?.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus());
      return;
    }
    if (base) change.mutate(base);
    else create.mutate();
  }

  async function reload() {
    unread = false;
    let now: Webhook | undefined;
    try {
      now = await current?.();
    } catch {
      unread = true;
      return;
    }
    if (!now) return onclose();
    base = now;
    d = draftOf(now);
    wrong = {};
    refused = undefined;
    focusFirst();
  }
</script>

{#snippet text(field: "name" | "url" | "other", label: string, help: string, type = "text")}
  <div class="k-field" class:k-field--error={wrong[field]}>
    <label for="{id}-{field}">{label}</label>
    <input
      id="{id}-{field}"
      class="k-input"
      {type}
      bind:value={d[field]}
      autocomplete="off"
      spellcheck="false"
      aria-invalid={wrong[field] ? "true" : undefined}
      aria-describedby={wrong[field] ? `${id}-${field}-h ${id}-${field}-e` : `${id}-${field}-h`}
    />
    <p class="help" id="{id}-{field}-h">{help}</p>
    {#if wrong[field]}<p class="k-field-msg" id="{id}-{field}-e">{wrong[field]}</p>{/if}
  </div>
{/snippet}

<form class="k-panel wh-form" bind:this={form} onsubmit={submit} aria-labelledby="{id}-f" novalidate>
  <h2 id="{id}-f">{base ? m.editTitle({ name: base.name }) : m.newTitle()}</h2>
  {#if refused}
    <div class="k-callout k-callout--warn" role="alert">
      <Icon name="warn" />
      <div>
        <p>{refused.text}</p>
        {#if unread}<p>{m.loadFailed({ name: base?.name ?? "" })}</p>{/if}
        {#if refused.stale}<button type="button" class="k-btn" onclick={reload}>{m.loadCurrent()}</button>{/if}
      </div>
    </div>
  {/if}
  {@render text("name", m.nameLabel(), m.nameHelp())}
  {@render text("url", m.urlLabel(), m.urlHelp(), "url")}
  <fieldset aria-describedby={wrong.events ? `${id}-events-h ${id}-events-e` : `${id}-events-h`}>
    <legend>{m.eventsLegend()}</legend>
    <p class="help" id="{id}-events-h">{m.eventsHelp()}</p>
    {#if wrong.events}<div class="k-field--error">
        <p class="k-field-msg" id="{id}-events-e">{wrong.events}</p>
      </div>{/if}
    {#each GROUPS as group, g (g)}
      <h3 id="{id}-g{g}">{group.title()}</h3>
      <div class="wh-events" role="group" aria-labelledby="{id}-g{g}">
        {#each group.events as [type, label] (type)}
          <label class="k-check">
            <input
              type="checkbox"
              value={type}
              bind:group={d.events}
              aria-invalid={wrong.events ? "true" : undefined}
            />
            <span>{label()}<span class="wh-type mono">{type}</span></span>
          </label>
        {/each}
      </div>
    {/each}
  </fieldset>
  {@render text("other", m.otherLabel(), m.otherHelp())}
  <div class="wh-acts">
    <button class="k-btn k-btn--primary" type="submit" disabled={busy}>
      {base ? (busy ? m.saving() : m.save()) : busy ? m.creating() : m.create()}
    </button>
    <button class="k-btn" type="button" disabled={create.isPending} onclick={onclose}>{m.cancel()}</button>
  </div>
</form>
