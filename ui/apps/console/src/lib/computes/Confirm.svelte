<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A confirm step before Stop and Delete (wireframe compute: "say what happens to running queries before they
     act"): a native modal dialog, so focus stays inside and Escape cancels. `typed` asks for a word (the
     compute's name) before the action is enabled. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import * as m from "#lib/i18n/gen/states.ts";
  import { followHidden } from "#lib/ui/hidden.ts";

  let {
    open = $bindable(false),
    title,
    action,
    danger = false,
    busy = false,
    typed,
    typedLabel,
    dismiss,
    onconfirm,
    children,
  }: {
    open?: boolean;
    title: string;
    action: string;
    danger?: boolean;
    busy?: boolean;
    typed?: string;
    typedLabel?: string;
    /** The button that closes without acting; "Cancel" unless the action is itself a cancel. */
    dismiss?: string;
    onconfirm: () => void;
    children: Snippet;
  } = $props();

  let dialog: HTMLDialogElement | undefined = $state();
  let word = $state("");
  const id = $props.id();

  $effect(() => {
    if (!dialog) return;
    if (open && !dialog.open) {
      word = "";
      dialog.showModal();
    } else if (!open && dialog.open) dialog.close();
  });
  $effect(() => {
    if (!dialog || !open) return;
    return followHidden(dialog, (hidden) => {
      if (hidden) open = false;
    });
  });

  const ready = $derived(!busy && (typed === undefined || word === typed));
</script>

<!-- Escape: `cancel` fires at once, `close` only in a later task. `open` follows `cancel`, and a `close` that arrives
     after the dialog was opened again (a quick second pick) is stale and leaves `open` alone. -->
<dialog
  bind:this={dialog}
  class="k-dialog k-confirm"
  aria-labelledby="{id}-h"
  oncancel={() => (open = false)}
  onclose={() => {
    if (!dialog?.open) open = false;
  }}
>
  <form
    method="dialog"
    novalidate
    onsubmit={(e) => {
      e.preventDefault();
      if (ready) onconfirm();
    }}
  >
    <header><h2 id="{id}-h">{title}</h2></header>
    <div class="body stack">
      {@render children()}
      {#if typed !== undefined}
        <div class="k-field">
          <label for="{id}-w">{typedLabel}</label>
          <input id="{id}-w" class="k-input mono" bind:value={word} autocomplete="off" spellcheck="false" />
        </div>
      {/if}
    </div>
    <footer>
      <button type="button" class="k-btn" onclick={() => (open = false)}>{dismiss ?? m.cancel()}</button>
      <button class="k-btn {danger ? 'k-btn--danger' : 'k-btn--primary'}" disabled={!ready}>{action}</button>
    </footer>
  </form>
</dialog>
