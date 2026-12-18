<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The frame of the Files tab's reading dialogs (a file's versions, the deleted files of a path): a native modal, so
     focus stays inside, Escape closes, and focus goes back to the button that opened it. Shown while `open`;
     `onclose` once it has closed. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import * as m from "#lib/i18n/gen/catalog.ts";

  let {
    open = $bindable(true),
    title,
    onclose,
    children,
  }: { open?: boolean; title: string; onclose: () => void; children: Snippet } = $props();

  let dialog: HTMLDialogElement | undefined = $state();
  const id = $props.id();

  $effect(() => {
    if (!dialog) return;
    if (open && !dialog.open) dialog.showModal();
    else if (!open && dialog.open) dialog.close();
  });
</script>

<dialog bind:this={dialog} class="k-dialog f-dialog" aria-labelledby="{id}-h" {onclose}>
  <header><h2 id="{id}-h">{title}</h2></header>
  <div class="body stack">{@render children()}</div>
  <footer><button type="button" class="k-btn" onclick={() => (open = false)}>{m.filesClose()}</button></footer>
</dialog>

<style>
  .f-dialog {
    width: min(44rem, calc(100vw - 2 * var(--space-4)));
  }
</style>
