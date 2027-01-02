<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A short form, opened from a page's button or a row's menu. A native modal dialog: the focus starts in the first
     field and stays inside, a wrong field gets it when the form is sent, and Escape cancels. The caller closes it once
     the server has said yes: `open = false`, or it takes the dialog off the page. A refusal is shown inside, beside
     what was typed: in `notice` when the fields may be longer than the screen. -->
<script lang="ts">
  import { type Snippet, tick } from "svelte";
  import { close } from "#lib/i18n/gen/dialog.ts";
  import * as m from "#lib/i18n/gen/states.ts";
  import { followHidden } from "./hidden.ts";
  import Icon from "./Icon.svelte";

  let {
    open = $bindable(false),
    title,
    action,
    busy = false,
    locked = false,
    wide = false,
    look,
    quiet = false,
    danger = false,
    other,
    onsubmit,
    onback,
    onclose,
    notice,
    children,
  }: {
    open?: boolean;
    title: string;
    /** The words of the button that sends the form; without it there is nothing to send, only things to choose. */
    action?: string;
    busy?: boolean;
    /** It cannot be cancelled now: the answer on its way is shown only once. */
    locked?: boolean;
    /** Room for two columns, for a list of choices. */
    wide?: boolean;
    /** A window of its own: with a close button, on a phone the whole page, or `small` at its bottom. */
    look?: "window" | "small";
    /** Its last button only closes it: the main one stands among what it shows. */
    quiet?: boolean;
    /** It deletes something. */
    danger?: boolean;
    /** In place of Cancel: another button, or none (`null`) when there is nothing left to cancel. */
    other?: Snippet | null;
    onsubmit?: () => void;
    /** This is a second window: its left button goes back to the first one. */
    onback?: () => void;
    /** It was cancelled or closed. */
    onclose?: () => void;
    /** Between the fields and the buttons, always in sight. */
    notice?: Snippet;
    children: Snippet;
  } = $props();

  let dialog: HTMLDialogElement | undefined = $state();
  const id = $props.id();
  const toWrong = () => dialog?.querySelector<HTMLElement>(".body :is([aria-invalid='true'], [data-problem])")?.focus();
  // What only the server can tell is wrong comes with its answer, when the fields can be used again.
  $effect(() => {
    if (!busy) toWrong();
  });

  $effect(() => {
    if (!dialog) return;
    if (open && !dialog.open) {
      dialog.showModal();
      // The browser would start at the first label's help button.
      dialog.querySelector<HTMLElement>(".body :is(input, select, textarea)")?.focus();
    } else if (!open && dialog.open) dialog.close();
  });

  let hidden = $state(false);
  $effect(() => {
    if (!dialog || !open) return;
    hidden = false;
    return followHidden(dialog, (now) => (hidden = now));
  });
  $effect(() => {
    if (hidden && !locked) open = false;
  });
</script>

<!-- `close` comes in a later task than `cancel`; one that arrives after the dialog was opened again is stale. -->
<dialog
  bind:this={dialog}
  class="k-dialog"
  class:k-confirm={!look}
  class:k-dialog--wide={wide}
  class:k-window={look}
  class:k-window--small={look === "small"}
  aria-labelledby="{id}-h"
  oncancel={(e) => {
    if (locked) e.preventDefault();
    else open = false;
  }}
  onclose={() => {
    if (dialog?.open) return;
    // A browser may close it at a second Escape whatever `cancel` said. The caller's own close, `open = false`, can
    // come before its `locked` ends, and stays closed.
    if (locked && open) return dialog?.showModal();
    open = false;
    onclose?.();
  }}
>
  <form
    method="dialog"
    novalidate
    onsubmit={async (e) => {
      e.preventDefault();
      if (busy) return;
      onsubmit?.();
      await tick();
      toWrong();
    }}
  >
    <header>
      <h2 id="{id}-h">{title}</h2>
      {#if look}
        <button
          type="button"
          class="k-btn k-btn--ghost k-btn--icon"
          aria-label={close()}
          disabled={locked}
          onclick={() => (open = false)}
        >
          <Icon name="x" />
        </button>
      {/if}
    </header>
    <div class="body stack">{@render children()}</div>
    {#if notice}<div class="notice">{@render notice()}</div>{/if}
    <footer>
      {#if other}{@render other()}
      {:else if other === undefined}
        <button type="button" class="k-btn" disabled={locked} onclick={onback ?? (() => (open = false))}>
          {onback ? m.back() : m.cancel()}
        </button>
      {/if}
      {#if action}<button class={["k-btn", danger ? "k-btn--danger" : !quiet && "k-btn--primary"]} disabled={busy}>
          {action}
        </button>{/if}
    </footer>
  </form>
</dialog>
