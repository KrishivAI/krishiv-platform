<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A secret's comment, saved against the version it was opened at: a change someone else made in the meantime is
     not overwritten, the form offers to load it. -->
<script lang="ts">
  import { createMutation } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/secrets.ts";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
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

  // svelte-ignore state_referenced_locally
  let base = $state.raw(secret);
  // svelte-ignore state_referenced_locally
  let comment = $state(secret.comment ?? "");
  let wrong = $state("");
  /** The last "Load current version" could not read the secret: the draft is kept. */
  let unread = $state(false);
  let input: HTMLInputElement | undefined = $state();

  const save = createMutation(() => ({
    mutationFn: () => saveComment(ws, base, comment),
    onSuccess: () => onsaved(m.commentSaved({ name: base.name })),
  }));
  const refused = $derived(save.isError ? refusal(save.error, "comment", base.name) : undefined);

  function submit() {
    wrong = commentProblem(comment) ?? "";
    if (!wrong) save.mutate();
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

<FormDialog
  open
  title={m.commentTitle({ name: base.name })}
  action={save.isPending ? m.saving() : m.save()}
  busy={save.isPending}
  onsubmit={submit}
  {onclose}
  notice={refused ? notice : undefined}
>
  <Field label={m.commentLabel()} help={m.commentHelp()} hint={m.commentHint()} error={wrong || undefined}>
    {#snippet control(at)}
      <input class="k-input" {...at} bind:this={input} bind:value={comment} autocomplete="off" />
    {/snippet}
  </Field>
</FormDialog>

{#snippet notice()}
  <div class="k-callout k-callout--warn" role="alert">
    <Icon name="warn" />
    <div>
      <p>{refused?.text}</p>
      {#if unread}<p>{m.loadFailed({ name: base.name })}</p>{/if}
      {#if refused?.stale}<button type="button" class="k-btn" onclick={reload}>{m.loadCurrent()}</button>{/if}
    </div>
  </div>
{/snippet}
