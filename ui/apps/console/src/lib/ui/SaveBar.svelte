<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The one save bar of a page of settings, last in its `<form>`. It is there only while something is unsaved (or
     being saved) and stays at the bottom of the window. It leaves when its buttons have done their work, so the page
     moves the focus: to what was saved, or on Discard to the first field that was changed.

       {#if changed.length > 0 || save.isPending}
         <SaveBar text={m.unsaved({ count })} busy={save.isPending} save={…} discard={m.discard()} ondiscard={…} />
       {/if} -->
<script lang="ts">
  let {
    text,
    save,
    discard,
    busy = false,
    ondiscard,
  }: {
    /** What is unsaved. */
    text: string;
    /** The submit button's words, those for "saving" while `busy`. */
    save: string;
    discard: string;
    busy?: boolean;
    ondiscard: () => void;
  } = $props();
</script>

<div class="k-save-bar">
  <span class="muted">{text}</span>
  <span class="spacer"></span>
  <button class="k-btn" type="button" disabled={busy} onclick={ondiscard}>{discard}</button>
  <button class="k-btn k-btn--primary" type="submit" disabled={busy}>{save}</button>
</div>
