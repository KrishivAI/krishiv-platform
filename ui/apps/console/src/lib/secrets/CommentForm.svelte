<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A secret's comment, saved against the version it was opened at: a change someone else made in the meantime is
     not overwritten, the form offers to load it. -->
<script lang="ts">
  import { createMutation } from "@tanstack/svelte-query";
  import { onMount } from "svelte";
  import * as m from "#lib/i18n/gen/secrets.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import { commentProblem, refusal, type Secret } from "./model.ts";
  import { saveComment } from "./queries.ts";

  let {
    ws,
    secret,
    current,
    onclose,
    onsaved,
  }: {
    ws: string;
    secret: Secret;
    /** The secret as the server has it now; undefined when it is gone. Throws when it cannot be read. */
    current: () => Promise<Secret | undefined>;
    onclose: () => void;
    onsaved: (said: string) => void;
  } = $props();

  const id = $props.id();
  // svelte-ignore state_referenced_locally
  let base = $state.raw(secret);
  // svelte-ignore state_referenced_locally
  let comment = $state(secret.comment ?? "");
  let wrong = $state("");
  /** The last "Load current version" could not read the secret: the draft is kept. */
  let unread = $state(false);
  let input: HTMLInputElement | undefined = $state();
  onMount(() => input?.focus());

  const save = createMutation(() => ({
    mutationFn: () => saveComment(ws, base, comment),
    onSuccess: () => onsaved(m.commentSaved({ name: base.name })),
  }));
  const refused = $derived(save.isError ? refusal(save.error, "comment", base.name) : undefined);

  function submit(e: SubmitEvent) {
    e.preventDefault();
    if (save.isPending) return;
    wrong = commentProblem(comment) ?? "";
    if (wrong) input?.focus();
    else save.mutate();
  }

  async function reload() {
    unread = false;
    let now: Secret | undefined;
    try {
      now = await current();
    } catch {
      unread = true;
      return;
    }
    if (!now) return onclose();
    base = now;
    comment = now.comment ?? "";
    wrong = "";
    save.reset();
    input?.focus();
  }
</script>

<form class="k-panel se-form" onsubmit={submit} aria-labelledby="{id}-f" novalidate>
  <h2 id="{id}-f">{m.commentTitle({ name: base.name })}</h2>
  {#if refused}
    <div class="k-callout k-callout--warn" role="alert">
      <Icon name="warn" />
      <div>
        <p>{refused.text}</p>
        {#if unread}<p>{m.loadFailed({ name: base.name })}</p>{/if}
        {#if refused.stale}<button type="button" class="k-btn" onclick={reload}>{m.loadCurrent()}</button>{/if}
      </div>
    </div>
  {/if}
  <div class="k-field" class:k-field--error={wrong}>
    <label for="{id}-c">{m.commentLabel()}</label>
    <input
      id="{id}-c"
      class="k-input"
      bind:this={input}
      bind:value={comment}
      autocomplete="off"
      aria-invalid={wrong ? "true" : undefined}
      aria-describedby={wrong ? `${id}-h ${id}-e` : `${id}-h`}
    />
    <p class="help" id="{id}-h">{m.commentHelp()}</p>
    {#if wrong}<p class="k-field-msg" id="{id}-e">{wrong}</p>{/if}
  </div>
  <div class="se-acts">
    <button class="k-btn k-btn--primary" type="submit" disabled={save.isPending}>
      {save.isPending ? m.saving() : m.save()}
    </button>
    <button class="k-btn" type="button" onclick={onclose}>{m.cancel()}</button>
  </div>
</form>
