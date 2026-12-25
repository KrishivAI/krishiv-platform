<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A new webhook, or the name, address and events of one. A new one's answer holds the signing secret: it goes to
     the page, which shows it once, so the dialog cannot close while the call is on its way. A change is saved against
     the version it was opened at; when someone else changed the webhook, the form offers to load theirs. -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { SECRET } from "#lib/api/secret.ts";
  import * as m from "#lib/i18n/gen/webhooks.ts";
  import FieldRow from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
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
  let first: HTMLInputElement | undefined = $state();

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

  function submit() {
    refused = undefined;
    unread = false;
    wrong = problems(d);
    if (Object.keys(wrong).length > 0) return;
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
    await tick();
    first?.focus();
  }
</script>

<FormDialog
  open
  wide
  title={base ? m.editTitle({ name: base.name }) : m.newTitle()}
  action={base ? (busy ? m.saving() : m.save()) : busy ? m.creating() : m.create()}
  {busy}
  locked={create.isPending}
  onsubmit={submit}
  {onclose}
  notice={refused ? notice : undefined}
>
  <div class="k-form-row">
    <FieldRow label={m.nameLabel()} help={m.nameHelp()} error={wrong.name}>
      {#snippet control(at)}
        <input
          class="k-input"
          {...at}
          bind:this={first}
          bind:value={d.name}
          autocomplete="off"
          autocapitalize="off"
          spellcheck="false"
        />
      {/snippet}
    </FieldRow>
    <FieldRow label={m.urlLabel()} help={m.urlHelp()} hint={m.urlHint()} error={wrong.url}>
      {#snippet control(at)}
        <input class="k-input" type="url" {...at} bind:value={d.url} autocomplete="off" spellcheck="false" />
      {/snippet}
    </FieldRow>
  </div>
  <fieldset class="wh-choices" aria-describedby={wrong.events ? `${id}-events-e` : undefined}>
    <legend>{m.eventsLegend()}</legend>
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
  <FieldRow label={m.otherLabel()} help={m.otherHelp()} error={wrong.other}>
    {#snippet control(at)}
      <input class="k-input" {...at} bind:value={d.other} autocomplete="off" spellcheck="false" />
    {/snippet}
  </FieldRow>
</FormDialog>

{#snippet notice()}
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
{/snippet}
