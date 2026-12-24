<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A new tag, or another tag's values and description. The key is fixed once the tag is made. -->
<script lang="ts">
  import { createMutation, type InfiniteData, useQueryClient } from "@tanstack/svelte-query";
  import { onMount, tick } from "svelte";
  import * as m from "#lib/i18n/gen/tags.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import {
    changeBody,
    ChangedMeanwhile,
    createBody,
    type Draft,
    draftOf,
    type Field,
    overwrites,
    problems,
    refusal,
    type Tag,
  } from "./model.ts";
  import { changeTag, createTag, readTag, tagsKey } from "./queries.ts";

  let {
    ws,
    tag,
    onclose,
    onsaved,
  }: {
    ws: string;
    /** The tag to change; none makes a new one. */
    tag?: Tag;
    onclose: () => void;
    onsaved: (said: string) => void;
  } = $props();

  const id = $props.id();
  const client = useQueryClient();
  // svelte-ignore state_referenced_locally
  const opened = tag;
  /** The tag as this person last saw it: as it was opened or, after a refused save, as the list shows it. */
  let seen = opened;
  // svelte-ignore state_referenced_locally
  const draft = $state(draftOf(tag));
  let wrong = $state.raw<Partial<Record<Field, string>>>({});
  let form: HTMLFormElement | undefined = $state();
  const focus = (selector: string) => form?.querySelector<HTMLElement>(selector)?.focus();
  onMount(() => focus("input, textarea"));

  const save = createMutation(() => ({
    mutationFn: async (sent: Draft) => {
      if (!opened) return createTag(ws, createBody(sent));
      if (!changeBody(sent, opened)) return opened;
      const now = await readTag(ws, opened.id);
      const change = changeBody(sent, opened, now);
      if (!change) return now;
      if (overwrites(change, seen ?? opened, now)) throw new ChangedMeanwhile();
      return changeTag(ws, now, change);
    },
    onSuccess: (now: Tag) => onsaved(tag ? m.saved({ key: now.key }) : m.created({ key: now.key })),
    // The list shows what the refusal is about: a tag made or changed since it was read, or a request that did land.
    onError: async () => {
      await client.invalidateQueries({ queryKey: tagsKey(ws) });
      const list = client.getQueryData<InfiniteData<{ items: Tag[] }>>(tagsKey(ws));
      seen = list?.pages.flatMap((page) => page.items).find((t) => t.id === opened?.id) ?? seen;
    },
  }));
  const refused = $derived(save.isError ? refusal(save.error, !tag, tag?.key ?? save.variables?.key.trim() ?? "") : "");

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    if (save.isPending) return;
    wrong = problems(draft, opened);
    if (Object.keys(wrong).length === 0) return save.mutate({ ...draft });
    await tick();
    focus("[aria-invalid='true']");
  }
</script>

{#snippet notes(field: Field, help: string)}
  <p class="help" id="{id}-{field}-h">{help}</p>
  {#if wrong[field]}<p class="k-field-msg" id="{id}-{field}-e">{wrong[field]}</p>{/if}
{/snippet}

<form class="k-panel tg-form" bind:this={form} onsubmit={submit} aria-labelledby="{id}-f" novalidate>
  <h2 id="{id}-f">{tag ? m.editTitle({ key: tag.key }) : m.newTitle()}</h2>
  {#if refused}
    <div class="k-callout k-callout--warn" role="alert">
      <Icon name="warn" />
      <p>{refused}</p>
    </div>
  {/if}
  {#if !tag}
    <div class="k-field" class:k-field--error={wrong.key}>
      <label for="{id}-key">{m.keyLabel()}</label>
      <input
        id="{id}-key"
        class="k-input"
        bind:value={draft.key}
        readonly={save.isPending}
        autocomplete="off"
        spellcheck="false"
        aria-invalid={wrong.key ? "true" : undefined}
        aria-describedby={wrong.key ? `${id}-key-h ${id}-key-e` : `${id}-key-h`}
      />
      {@render notes("key", m.keyHelp())}
    </div>
  {/if}
  <div class="k-field" class:k-field--error={wrong.values}>
    <label for="{id}-values">{m.valuesLabel()}</label>
    <textarea
      id="{id}-values"
      class="k-textarea"
      rows="5"
      bind:value={draft.values}
      readonly={save.isPending}
      spellcheck="false"
      aria-invalid={wrong.values ? "true" : undefined}
      aria-describedby={wrong.values ? `${id}-values-h ${id}-values-e` : `${id}-values-h`}></textarea>
    {@render notes("values", m.valuesHelp())}
  </div>
  <div class="k-field" class:k-field--error={wrong.description}>
    <label for="{id}-description">{m.descriptionLabel()}</label>
    <textarea
      id="{id}-description"
      class="k-textarea"
      rows="3"
      bind:value={draft.description}
      readonly={save.isPending}
      aria-invalid={wrong.description ? "true" : undefined}
      aria-describedby={wrong.description ? `${id}-description-h ${id}-description-e` : `${id}-description-h`}
    ></textarea>
    {@render notes("description", m.descriptionHelp())}
  </div>
  <div class="tg-acts">
    <button class="k-btn k-btn--primary" type="submit" disabled={save.isPending}>
      {#if tag}{save.isPending ? m.saving() : m.save()}{:else}{save.isPending ? m.creating() : m.create()}{/if}
    </button>
    <button class="k-btn" type="button" onclick={onclose}>{m.cancel()}</button>
  </div>
</form>
