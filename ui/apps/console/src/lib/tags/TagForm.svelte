<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A new tag, or another tag's values and description. The key is fixed once the tag is made. -->
<script lang="ts">
  import { createMutation, type InfiniteData, useQueryClient } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/tags.ts";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import {
    changeBody,
    ChangedMeanwhile,
    createBody,
    type Draft,
    draftOf,
    type Field as Named,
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

  const client = useQueryClient();
  // svelte-ignore state_referenced_locally
  const opened = tag;
  /** The tag as this person last saw it: as it was opened or, after a refused save, as the list shows it. */
  let seen = opened;
  // svelte-ignore state_referenced_locally
  const draft = $state(draftOf(tag));
  let wrong = $state.raw<Partial<Record<Named, string>>>({});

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

  function submit() {
    wrong = problems(draft, opened);
    if (Object.keys(wrong).length === 0) save.mutate({ ...draft });
  }
</script>

<FormDialog
  open
  title={tag ? m.editTitle({ key: tag.key }) : m.newTitle()}
  action={tag ? (save.isPending ? m.saving() : m.save()) : save.isPending ? m.creating() : m.create()}
  busy={save.isPending}
  onsubmit={submit}
  {onclose}
  notice={refused ? notice : undefined}
>
  {#if !tag}
    <Field label={m.keyLabel()} hint={m.keyHint()} help={m.keyHelp()} error={wrong.key}>
      {#snippet control(at)}
        <input
          class="k-input"
          {...at}
          bind:value={draft.key}
          readonly={save.isPending}
          autocomplete="off"
          spellcheck="false"
        />
      {/snippet}
    </Field>
  {/if}
  <Field label={m.valuesLabel()} hint={m.valuesHint()} help={m.valuesHelp()} error={wrong.values}>
    {#snippet control(at)}
      <textarea
        class="k-textarea"
        {...at}
        rows="5"
        bind:value={draft.values}
        readonly={save.isPending}
        spellcheck="false"></textarea>
    {/snippet}
  </Field>
  <Field label={m.descriptionLabel()} help={m.descriptionHelp()} error={wrong.description}>
    {#snippet control(at)}
      <textarea class="k-textarea" {...at} rows="3" bind:value={draft.description} readonly={save.isPending}></textarea>
    {/snippet}
  </Field>
</FormDialog>

{#snippet notice()}
  <div class="k-callout k-callout--warn" role="alert">
    <Icon name="warn" />
    <p>{refused}</p>
  </div>
{/snippet}
