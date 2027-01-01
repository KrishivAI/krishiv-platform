<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The console's one help popover: an (i) button that opens a short text (at most 60 words). Rules and limits go
     here, not on the page. `PageHead` puts it beside the title and `Field` beside a label; elsewhere it stands
     beside a heading or a label, never inside one:

       <HelpTip topic={m.keys()} help={m.keysHelp()} />

     `help` is a text, or a snippet for more than one paragraph. `id` names the text, so a field can point at it while
     the popover is closed. The browser's Popover API opens it in the top layer and closes it on Escape (the focus goes
     back to the button) or a press elsewhere. What a person must read before acting (an error, a warning, what a
     delete destroys, a cost) stays on the page. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import * as f from "#lib/i18n/gen/frame.ts";
  import Icon from "./Icon.svelte";
  import { place } from "./place.ts";

  let {
    topic,
    help,
    id,
    docs,
  }: {
    /** What the help is about, in the button's name: "Help: Branch name". */
    topic: string;
    help: string | Snippet;
    /** The id of the text, for a field's `aria-describedby`. */
    id?: string;
    /** A documentation page for "Learn more". */
    docs?: string;
  } = $props();

  const uid = $props.id();
  const text = $derived(id ?? `${uid}-text`);
  let button = $state<HTMLButtonElement>();
  let panel = $state<HTMLDivElement>();
  let open = $state(false);

  function put() {
    if (button && panel) place(button, panel, 320);
  }
</script>

<!-- The panel does not move with the page by itself, so it follows its button. -->
<svelte:window onscrollcapture={() => open && put()} onresize={() => open && put()} />

<span class="k-help">
  <button bind:this={button} class="k-help-btn" type="button" popovertarget="{uid}-panel" aria-expanded={open}>
    <Icon name="info" small />
    <span class="sr-only">{f.helpAbout({ topic })}</span>
  </button>
  <!-- Named only while it is open: a closed one would be a second element labelled like its field. -->
  <div
    bind:this={panel}
    id="{uid}-panel"
    class="k-help-pop"
    popover="auto"
    role="dialog"
    tabindex="-1"
    aria-label={open ? f.helpAbout({ topic }) : undefined}
    aria-describedby={text}
    onbeforetoggle={(e) => {
      if (e.newState === "open") put();
    }}
    ontoggle={(e) => {
      open = e.newState === "open";
      if (!open) return;
      // This event comes a moment after the panel shows; the page may have moved since, and nothing followed it.
      put();
      panel?.focus({ preventScroll: true });
    }}
  >
    <div id={text} class="k-help-text">
      {#if typeof help === "string"}<p>{help}</p>{:else}{@render help()}{/if}
    </div>
    {#if docs}
      <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- a page of the documentation, not of the console -->
      <a href={docs} target="_blank" rel="noreferrer">{f.learnMore()}</a>
    {/if}
  </div>
</span>
