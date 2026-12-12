<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- A button with a menu (WAI-ARIA menu button): opens on click, Enter or Down; arrows move, Escape and a click
     outside close and give focus back to the button. -->
<script lang="ts">
  import type { Snippet } from "svelte";

  let {
    label,
    button,
    items,
    buttonClass = "k-btn k-btn--icon",
    align = "end",
  }: {
    label: string;
    button: Snippet;
    items: Snippet<[() => void]>;
    buttonClass?: string;
    align?: "start" | "end";
  } = $props();

  let open = $state(false);
  let root: HTMLElement | undefined = $state();
  let trigger: HTMLButtonElement | undefined = $state();
  const id = $props.id();

  function menuItems(): HTMLElement[] {
    return [...(root?.querySelectorAll<HTMLElement>('[role^="menuitem"]') ?? [])];
  }

  function close(focus = true) {
    open = false;
    if (focus) trigger?.focus();
  }

  async function show(first = true) {
    open = true;
    await Promise.resolve();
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
    <div class={["k-menu", "k-dd-menu", align]} role="menu" {id} aria-label={label} tabindex="-1" onkeydown={onMenuKey}>
      {@render items(() => close())}
    </div>
  {/if}
</div>
