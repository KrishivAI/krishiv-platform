<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Puts a tag on data named by its full name, or changes the value where the tag already is. -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { onMount } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import { lookupQuery } from "#lib/catalog/objects.ts";
  import * as m from "#lib/i18n/gen/tags-assign.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import {
    assignBody,
    type AssignField,
    type AssignProblems,
    assignProblems,
    assignRefusal,
    kindText,
    pick,
    placeOf,
    placeText,
    type TagAssignment,
    type TagAssignmentBody,
    type Target,
    targetOf,
    targets,
  } from "./assign.ts";
  import type { Tag } from "./model.ts";
  import { assignTag, tagPageKeys } from "./queries.ts";

  let {
    ws,
    tag,
    at,
    removed = false,
    onclose,
    onsaved,
  }: {
    ws: string;
    tag: Tag;
    /** Where the tag is, to change its value there; none puts it on something new. */
    at?: TagAssignment;
    /** The tag was taken off that place while the form was open. */
    removed?: boolean;
    onclose: () => void;
    onsaved: (said: string) => void;
  } = $props();

  const id = $props.id();
  const client = useQueryClient();
  // svelte-ignore state_referenced_locally
  const fixed = at ? targetOf(at) : undefined;
  // svelte-ignore state_referenced_locally
  const draft = $state({ object: fixed?.name ?? "", column: at?.column ?? "", value: at?.value ?? "" });
  /** What has the name typed, when that is more than one thing. */
  let several = $state.raw<Target[]>([]);
  let which = $state("");
  let wrong = $state.raw<AssignProblems>({});
  let form: HTMLFormElement | undefined = $state();
  const place = $derived(at ? placeOf(at) : placeText(draft.object.trim(), draft.column.trim()));
  const focus = (selector: string) => form?.querySelector<HTMLElement>(selector)?.focus();
  onMount(() => focus("input, select"));
  // Once the form can be used again: a disabled select takes no focus.
  $effect(() => {
    if (!save.isPending && Object.keys(wrong).length > 0) focus("[aria-invalid='true']");
  });

  /** The form as it was when it was sent, which a later edit does not change. */
  interface Asked {
    name: string;
    which: string;
    column: string;
    body: TagAssignmentBody;
  }

  async function look(name: string): Promise<Target[]> {
    try {
      return targets((await client.fetchQuery({ ...lookupQuery(ws, name), staleTime: 0, retry: false })).items);
    } catch (error) {
      if (error instanceof ApiError && error.status === 404) return [];
      throw error;
    }
  }
  /** The object to tag, or undefined with what is wrong shown. */
  async function target(asked: Asked): Promise<Target | undefined> {
    if (fixed) return fixed;
    let found: Target[];
    try {
      found = await look(asked.name);
    } catch {
      wrong = { object: m.objectUnchecked() };
      return undefined;
    }
    several = found.length > 1 ? found : [];
    const one = pick(found, asked.which, asked.column);
    if ("id" in one) return one;
    wrong = one;
    return undefined;
  }

  const save = createMutation(() => ({
    mutationFn: async (asked: Asked) => {
      const on = await target(asked);
      return on ? assignTag(ws, tag.id, on, asked.body) : undefined;
    },
    onSuccess: (now: TagAssignment | undefined) => {
      if (!now) return;
      onsaved(at && now.value ? m.changed({ place, value: now.value }) : m.assigned({ key: tag.key, place }));
    },
    // The page shows what the refusal is about: a tag changed or deleted since it was read, or a request that landed.
    onError: () => Promise.all(tagPageKeys(ws, tag.id).map((queryKey) => client.invalidateQueries({ queryKey }))),
  }));
  const refused = $derived(save.isError ? assignRefusal(save.error, tag.key, place) : "");

  function submit(e: SubmitEvent) {
    e.preventDefault();
    if (save.isPending) return;
    wrong = assignProblems(draft, tag);
    if (Object.keys(wrong).length > 0) return;
    save.mutate({ name: draft.object.trim(), which, column: draft.column, body: assignBody(draft, tag, at) });
  }
  const about = (field: AssignField, help: boolean) =>
    [help && `${id}-${field}-h`, wrong[field] && `${id}-${field}-e`].filter(Boolean).join(" ") || undefined;
  const invalid = (field: AssignField) => (wrong[field] ? "true" : undefined);
</script>

{#snippet notes(field: AssignField, help?: string)}
  {#if help}<p class="help" id="{id}-{field}-h">{help}</p>{/if}
  {#if wrong[field]}<p class="k-field-msg" id="{id}-{field}-e">{wrong[field]}</p>{/if}
{/snippet}

<form class="k-panel tg-form" bind:this={form} onsubmit={submit} aria-labelledby="{id}-f" novalidate>
  <h2 id="{id}-f">{at ? m.changeTitle({ place }) : m.assignTitle({ key: tag.key })}</h2>
  {#if refused || removed}
    <div class="k-callout k-callout--warn" role="alert">
      <Icon name="warn" />
      <p>{refused || m.wasRemoved({ place })}</p>
    </div>
  {/if}
  {#if !at}
    <div class="k-field" class:k-field--error={wrong.object}>
      <label for="{id}-object">{m.objectLabel()}</label>
      <input
        id="{id}-object"
        class="k-input"
        bind:value={draft.object}
        oninput={() => {
          several = [];
          which = "";
        }}
        readonly={save.isPending}
        autocomplete="off"
        spellcheck="false"
        aria-invalid={invalid("object")}
        aria-describedby={about("object", true)}
      />
      {@render notes("object", m.objectHelp())}
    </div>
    {#if several.length > 0}
      <div class="k-field" class:k-field--error={wrong.which}>
        <label for="{id}-which">{m.whichLabel()}</label>
        <span class="k-select-wrap">
          <select
            id="{id}-which"
            class="k-select"
            bind:value={which}
            disabled={save.isPending}
            aria-invalid={invalid("which")}
            aria-describedby={about("which", true)}
          >
            <option value="">{m.whichRequired()}</option>
            {#each several as t (t.id)}<option value={t.id}>{kindText(t.kind)}</option>{/each}
          </select>
        </span>
        {@render notes("which", m.whichHelp())}
      </div>
    {/if}
    <div class="k-field" class:k-field--error={wrong.column}>
      <label for="{id}-column">{m.columnLabel()}</label>
      <input
        id="{id}-column"
        class="k-input"
        bind:value={draft.column}
        readonly={save.isPending}
        autocomplete="off"
        spellcheck="false"
        aria-invalid={invalid("column")}
        aria-describedby={about("column", true)}
      />
      {@render notes("column", m.columnHelp())}
    </div>
  {/if}
  {#if tag.allowed_values.length > 0}
    <div class="k-field" class:k-field--error={wrong.value}>
      <label for="{id}-value">{m.valueLabel()}</label>
      <span class="k-select-wrap">
        <select
          id="{id}-value"
          class="k-select"
          bind:value={draft.value}
          disabled={save.isPending}
          aria-invalid={invalid("value")}
          aria-describedby={about("value", false)}
        >
          <option value="">{m.valueChoose()}</option>
          {#each tag.allowed_values as v (v)}<option value={v}>{v}</option>{/each}
        </select>
      </span>
      {@render notes("value")}
    </div>
  {/if}
  <div class="tg-acts">
    <button class="k-btn k-btn--primary" type="submit" disabled={save.isPending}>
      {#if save.isPending}{m.saving()}{:else}{at ? m.save() : m.assign()}{/if}
    </button>
    <button class="k-btn" type="button" onclick={onclose}>{m.cancel()}</button>
  </div>
</form>
