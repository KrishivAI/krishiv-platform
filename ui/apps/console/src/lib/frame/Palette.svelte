<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The palette (UI9): `Ctrl K` or `/`. It lists the commands and filters them as the person types. It finds no objects:
     the server has no search over a workspace. Arrows move, Enter opens, Escape closes. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/frame.ts";
  import Icon from "#lib/ui/Icon.svelte";

  import type { Command } from "./menu";

  let { commands, open = $bindable(false) }: { commands: Command[]; open?: boolean } = $props();

  let dialog: HTMLDialogElement | undefined = $state();
  let q = $state("");
  let at = $state(0);
  const listId = $props.id();

  $effect(() => {
    if (!dialog) return;
    if (open && !dialog.open) {
      q = "";
      at = 0;
      dialog.showModal();
    } else if (!open && dialog.open) dialog.close();
  });

  const items = $derived.by((): Command[] => {
    const needle = q.trim().toLowerCase();
    return commands.filter((c) => c.label.toLowerCase().includes(needle));
  });

  function run(c: Command | undefined) {
    if (!c) return;
    open = false;
    c.run();
  }

  $effect(() => {
    if (at >= items.length) at = Math.max(0, items.length - 1);
  });

  function onKey(e: KeyboardEvent) {
    if (e.key === "ArrowDown") {
      e.preventDefault();
      at = items.length ? (at + 1) % items.length : 0;
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      at = items.length ? (at - 1 + items.length) % items.length : 0;
    } else if (e.key === "Enter") {
      e.preventDefault();
      run(items[at]);
    }
  }
</script>

<dialog
  bind:this={dialog}
  class="k-palette"
  aria-label={m.paletteLabel()}
  oncancel={() => (open = false)}
  onclose={() => {
    // A `close` that arrives after a quick reopen is stale (it is queued after Escape's `cancel`).
    if (!dialog?.open) open = false;
  }}
  onclick={(e) => {
    if (e.target === dialog) open = false;
  }}
>
  <div class="q">
    <Icon name="search" />
    <!-- svelte-ignore a11y_autofocus -->
    <input
      bind:value={q}
      autofocus
      role="combobox"
      aria-expanded="true"
      aria-controls={listId}
      aria-activedescendant={items[at] ? `${listId}-${at}` : undefined}
      aria-label={m.paletteLabel()}
      placeholder={m.commandsPlaceholder()}
      onkeydown={onKey}
    />
  </div>
  <ul id={listId} role="listbox" aria-label={m.paletteLabel()}>
    {#each items as item, i (item.id)}
      {#if i === 0}
        <li class="grp" role="presentation">{m.paletteCommands()}</li>
      {/if}
      <!-- svelte-ignore a11y_click_events_have_key_events -->
      <li
        id={`${listId}-${i}`}
        class={["it", i === at && "on"]}
        role="option"
        aria-selected={i === at}
        onclick={() => run(item)}
        onmousemove={() => (at = i)}
      >
        {item.label}
      </li>
    {:else}
      <li class="grp" role="presentation">{m.paletteEmpty({ q: q.trim() })}</li>
    {/each}
  </ul>
  <footer><span>{m.paletteHint()}</span></footer>
</dialog>
