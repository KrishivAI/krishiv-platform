<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A button with a menu (WAI-ARIA menu button): opens on click, Enter or Down; arrows move, Escape and a click
     outside close and give focus back to the button. -->
<script lang="ts">
  import type { Snippet } from "svelte";

  let {
    label,
    button,
    items,
    buttonClass = "k-btn k-btn--icon",
    place,
    ready,
  }: {
    label: string;
    button: Snippet;
    items: Snippet<[() => void]>;
    buttonClass?: string;
    /** Puts the menu somewhere else than under the button, for one inside a box that scrolls (`MoreMenu`). */
    place?: (button: HTMLElement, menu: HTMLElement) => void;
    /** Waited for before the menu opens, for entries that are loaded when they are first asked for. */
    ready?: () => Promise<unknown>;
  } = $props();

  let open = $state(false);
  let root: HTMLElement | undefined = $state();
  let trigger: HTMLButtonElement | undefined = $state();
  let menu: HTMLElement | undefined = $state();
  const id = $props.id();

  function menuItems(): HTMLElement[] {
    return [...(root?.querySelectorAll<HTMLElement>('[role^="menuitem"]') ?? [])];
  }

  function put() {
    if (open && trigger && menu) place?.(trigger, menu);
  }

  function close(focus = true) {
    open = false;
    if (focus) trigger?.focus();
  }

  export async function show(first = true) {
    if (ready) await ready();
    open = true;
    await Promise.resolve();
    put();
    const list = menuItems();
    (first ? list[0] : list.at(-1))?.focus();
  }

  function onMenuKey(e: KeyboardEvent) {
    const list = menuItems();
    const at = list.indexOf(document.activeElement as HTMLElement);
    if (e.key === "Escape") {
      e.preventDefault();
      close();
    } else if (e.key === "ArrowDown") {
      e.preventDefault();
      list[(at + 1) % list.length]?.focus();
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      list[(at - 1 + list.length) % list.length]?.focus();
    } else if (e.key === "Tab") {
      close(false);
    }
  }

  function onButtonKey(e: KeyboardEvent) {
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      void show(e.key === "ArrowDown");
    }
  }
</script>

<svelte:window
  onscrollcapture={put}
  onresize={put}
  onclick={(e) => {
    if (open && root && !root.contains(e.target as Node)) close(false);
  }}
/>

<div class="k-dd" bind:this={root}>
  <button
    bind:this={trigger}
    class={buttonClass}
    aria-label={label}
    aria-haspopup="menu"
    aria-expanded={open}
    aria-controls={open ? id : undefined}
    onclick={() => (open ? close() : show())}
    onkeydown={onButtonKey}
  >
    {@render button()}
  </button>
  {#if open}
    <div
      bind:this={menu}
      class="k-menu k-dd-menu"
      role="menu"
      {id}
      aria-label={label}
      tabindex="-1"
      onkeydown={onMenuKey}
    >
      {@render items(() => close())}
    </div>
  {/if}
</div>
