<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A create form of up to four fields, opened from the page's button. A native modal dialog: the focus starts in the
     first field and stays inside, and Escape cancels. The caller closes it (`open = false`) once the server has said
     yes; a refusal is shown inside, beside what was typed. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import * as m from "#lib/i18n/gen/states.ts";

  let {
    open = $bindable(false),
    title,
    action,
    busy = false,
    onsubmit,
    children,
  }: {
    open?: boolean;
    title: string;
    /** The words of the button that sends the form. */
    action: string;
    busy?: boolean;
    onsubmit: () => void;
    children: Snippet;
  } = $props();

  let dialog: HTMLDialogElement | undefined = $state();
  const id = $props.id();

  $effect(() => {
    if (!dialog) return;
    if (open && !dialog.open) {
      dialog.showModal();
      // The browser would start at the first label's help button.
      dialog.querySelector<HTMLElement>(".body :is(input, select, textarea)")?.focus();
    } else if (!open && dialog.open) dialog.close();
  });
</script>

<!-- `close` comes in a later task than `cancel`; one that arrives after the dialog was opened again is stale. -->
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
      if (!busy) onsubmit();
    }}
  >
    <header><h2 id="{id}-h">{title}</h2></header>
    <div class="body stack">{@render children()}</div>
    <footer>
      <button type="button" class="k-btn" onclick={() => (open = false)}>{m.cancel()}</button>
      <button class="k-btn k-btn--primary" disabled={busy}>{action}</button>
    </footer>
  </form>
</dialog>
